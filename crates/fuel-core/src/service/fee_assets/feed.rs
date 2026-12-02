//! Read the O2 prices(Vec<AssetId>) ABI from local chain state.
use super::FeeAssetRates;
use crate::service::adapters::BlockProducerAdapter;
use anyhow::{
    Context,
    ensure,
};
use fuel_core_services::{
    RunnableService,
    RunnableTask,
    StateWatcher,
    TaskNextAction,
};
use fuel_core_types::{
    fuel_asm::{
        GTFArgs,
        RegId,
        op,
    },
    fuel_tx::{
        AssetId,
        ContractId,
        Input,
        Output,
        Receipt,
        Transaction,
        policies::Policies,
    },
    services::executor::TransactionExecutionResult,
    tai64::Tai64,
};
use num_rational::Ratio;
use num_traits::CheckedMul;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    time::Duration,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub feed_asset_id: AssetId,
    pub decimals: u8,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub contract_id: ContractId,
    pub base: Asset,
    pub assets: BTreeMap<AssetId, Asset>,
    #[serde(default = "default_margin")]
    pub margin_bps: u32,
    #[serde(default = "default_threshold")]
    pub threshold_bps: u32,
    #[serde(default = "default_max_age")]
    pub max_age_secs: u64,
}

fn default_margin() -> u32 {
    2500
}
fn default_threshold() -> u32 {
    500
}
fn default_max_age() -> u64 {
    300
}

impl Config {
    pub(crate) fn validate(&self, base: &AssetId) -> anyhow::Result<()> {
        ensure!(
            !self.assets.is_empty() && !self.assets.contains_key(base),
            "Expected supplemental fee assets"
        );
        ensure!(
            self.base.decimals <= 38 && self.assets.values().all(|a| a.decimals <= 38),
            "Decimals must fit u128 powers of ten"
        );
        Ok(())
    }

    fn transaction(&self, base: AssetId) -> Transaction {
        // A VM CALL takes the contract ID and two pointers (selector and arguments).
        let data = 0x10;
        let call = 0x11;
        let pointer = 0x12;
        let code = [
            op::gtf_args(data, RegId::ZERO, GTFArgs::ScriptData),
            op::move_(call, RegId::SP),
            op::cfei(48),
            op::mcpi(call, data, 32),
            op::addi(pointer, data, 32),
            op::sw(call, pointer, 4),
            op::addi(pointer, pointer, 14),
            op::sw(call, pointer, 5),
            op::call(call, RegId::ZERO, data, RegId::CGAS),
            op::ret(RegId::ONE),
        ]
        .into_iter()
        .collect();
        let mut args = self.contract_id.to_vec();
        args.extend(6u64.to_be_bytes());
        args.extend(b"prices");
        args.extend((1u64.saturating_add(self.assets.len() as u64)).to_be_bytes());
        for asset in std::iter::once(&self.base).chain(self.assets.values()) {
            args.extend(asset.feed_asset_id.as_ref());
        }
        Transaction::script(
            4_000_000,
            code,
            args,
            Policies::new().with_max_fee(0),
            vec![
                Input::coin_signed(
                    Default::default(),
                    Default::default(),
                    1,
                    base,
                    Default::default(),
                    0,
                ),
                Input::contract(
                    fuel_core_types::fuel_tx::UtxoId::new([1; 32].into(), 0),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    self.contract_id,
                ),
            ],
            vec![Output::contract(1, Default::default(), Default::default())],
            vec![Default::default()],
        )
        .into()
    }
}

#[derive(Clone, Copy)]
struct Record {
    bid: u128,
    ask: u128,
    published: u64,
}

/// ABI encoding v1 uses big-endian words for vector length and enum discriminants.
fn records(mut bytes: &[u8], count: usize) -> Option<Vec<Option<Record>>> {
    fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
        let (word, rest) = bytes.split_first_chunk()?;
        *bytes = rest;
        Some(*word)
    }
    if u64::from_be_bytes(take(&mut bytes)?) != u64::try_from(count).ok()? {
        return None
    }
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        records.push(match u64::from_be_bytes(take(&mut bytes)?) {
            0 => None,
            1 => {
                let bid = u128::from_be_bytes(take(&mut bytes)?);
                let ask = u128::from_be_bytes(take(&mut bytes)?);
                let _feed_decimals = take::<1>(&mut bytes)?;
                let published = u64::from_be_bytes(take(&mut bytes)?);
                (bid > 0 && ask >= bid).then_some(Record {
                    bid,
                    ask,
                    published,
                })
            }
            _ => return None,
        });
    }
    bytes.is_empty().then_some(records)
}

pub(crate) struct Task {
    config: Config,
    tx: Transaction,
    producer: BlockProducerAdapter,
    rates: FeeAssetRates,
    interval: tokio::time::Interval,
    metrics: bool,
}

impl Task {
    pub fn new(
        config: Config,
        base: AssetId,
        producer: BlockProducerAdapter,
        rates: FeeAssetRates,
        metrics: bool,
    ) -> Self {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self {
            tx: config.transaction(base),
            config,
            producer,
            rates,
            interval,
            metrics,
        }
    }

    async fn read(&self) -> anyhow::Result<Vec<Option<Record>>> {
        let run = self
            .producer
            .block_producer
            .dry_run(
                vec![self.tx.clone()],
                None,
                None,
                Some(false),
                Some(0),
                false,
            )
            .await?;
        let [(_, status)] = run.transactions.as_slice() else {
            anyhow::bail!("Missing fee feed call result")
        };
        ensure!(
            matches!(status.result, TransactionExecutionResult::Success { .. }),
            "Fee feed call reverted"
        );
        status
            .result
            .receipts()
            .iter()
            .rev()
            .find_map(|r| match r {
                Receipt::ReturnData {
                    id,
                    data: Some(bytes),
                    ..
                } if *id == self.config.contract_id => {
                    records(bytes, self.config.assets.len().saturating_add(1))
                }
                _ => None,
            })
            .context("Invalid fee feed result")
    }

    fn update(&self, records: &[Option<Record>], now: u64) {
        let mut rates = self.rates.0.write();
        let Some(targets) = &mut rates.targets else {
            return
        };
        let mut values = records.iter().copied();
        let base = values.next().flatten();
        for (id, asset) in &self.config.assets {
            let pair = base.zip(values.next().flatten());
            let published = pair.map(|(a, b)| a.published.min(b.published));
            let age = published.and_then(|time| now.checked_sub(time));
            let rate = pair
                .filter(|(a, b)| {
                    a.published <= now
                        && b.published <= now
                        && age.is_some_and(|age| age <= self.config.max_age_secs)
                })
                .and_then(|(a, b)| {
                    Ratio::new(a.ask, b.bid)
                        .checked_mul(&Ratio::new(
                            10u128.pow(asset.decimals.into()),
                            10u128.pow(self.config.base.decimals.into()),
                        ))?
                        .checked_mul(&Ratio::new(
                            10_000 + u128::from(self.config.margin_bps),
                            10_000,
                        ))
                });
            if let Some(target) = targets.get_mut(id) {
                target.rate = rate;
                target.expires =
                    published.map(|time| time.saturating_add(self.config.max_age_secs));
            }
            if self.metrics {
                fuel_core_metrics::gas_price_metrics::gas_price_metrics().set_fee_feed(
                    id.to_string(),
                    age,
                    rate.is_none(),
                );
            }
        }
    }
}

#[async_trait::async_trait]
impl RunnableService for Task {
    const NAME: &'static str = "FeeAssetPriceFeed";
    type SharedData = ();
    type Task = Self;
    type TaskParams = ();
    fn shared_data(&self) {}
    async fn into_task(self, _: &StateWatcher, _: ()) -> anyhow::Result<Self> {
        Ok(self)
    }
}

impl RunnableTask for Task {
    async fn run(&mut self, watcher: &mut StateWatcher) -> TaskNextAction {
        tokio::select! {
            biased;
            _ = watcher.while_started() => return TaskNextAction::Stop,
            _ = self.interval.tick() => {}
        }
        let result = self.read().await;
        let now = u64::try_from(Tai64::now().to_unix()).unwrap_or_default();
        self.update(result.as_deref().unwrap_or_default(), now);
        TaskNextAction::always_continue(result)
    }
    async fn shutdown(self) -> anyhow::Result<()> {
        Ok(())
    }
}
