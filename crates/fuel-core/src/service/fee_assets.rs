//! Fee pricing policy shared by production, RPC and the transaction pool.
use fuel_core_types::{
    fuel_tx::AssetId,
    fuel_types::BlockHeight,
    services::txpool::{
        FeeAssetPrice,
        FeeAssetPrices,
        FeeRate,
    },
    tai64::Tai64,
};
use num_rational::Ratio;
use parking_lot::RwLock;
use primitive_types::{
    U256,
    U512,
};
use std::{
    collections::BTreeMap,
    num::NonZeroU64,
    ops::RangeInclusive,
    sync::Arc,
};

pub mod feed;

/// The local target expires when either side of the feed becomes stale.
#[derive(Clone, Debug, Default)]
struct Target {
    rate: Option<Ratio<u128>>,
    valid_at: Option<RangeInclusive<u64>>,
    threshold_bps: u32,
    announced: Option<Ratio<u128>>,
    announced_at_zero: Option<Ratio<u128>>,
    last_mint: Option<BlockHeight>,
}

impl Target {
    fn effective(
        &self,
        observed: Option<FeeRate>,
        time: Tai64,
    ) -> Option<(Ratio<u128>, bool)> {
        let old = self
            .announced
            .or_else(|| observed.map(|r| Ratio::new(r.0.into(), r.1.get().into())));
        let now = u64::try_from(time.to_unix()).unwrap_or_default();
        let proposed = self.rate.filter(|new| {
            self.valid_at
                .as_ref()
                .is_none_or(|span| span.contains(&now))
                && old.is_none_or(|old| changed(*new, old, self.threshold_bps))
        });
        Some((proposed.or(old)?, proposed.is_some()))
    }
}

#[derive(Debug, Default)]
struct Rates {
    observed: BTreeMap<AssetId, (FeeRate, BlockHeight)>,
    // Followers use published rates. Producers only quote configured assets.
    targets: Option<BTreeMap<AssetId, Target>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FeeAssetRates(Arc<RwLock<Rates>>);

impl FeeAssetRates {
    pub fn new(
        producer: bool,
        fixed: &BTreeMap<AssetId, NonZeroU64>,
        feed: Option<&feed::Config>,
        observed: BTreeMap<AssetId, (FeeRate, BlockHeight)>,
    ) -> Self {
        let targets = producer.then(|| {
            let mut targets: BTreeMap<_, _> = fixed
                .iter()
                .map(|(id, rate)| {
                    (
                        *id,
                        Target {
                            rate: Some(Ratio::from_integer(rate.get().into())),
                            ..Default::default()
                        },
                    )
                })
                .collect();
            if let Some(feed) = feed {
                targets.extend(feed.assets.keys().map(|asset| {
                    (
                        *asset,
                        Target {
                            threshold_bps: feed.threshold_bps,
                            ..Default::default()
                        },
                    )
                }));
            }
            targets
        });
        Self(Arc::new(RwLock::new(Rates { observed, targets })))
    }

    pub fn observe(
        &self,
        observations: &[(AssetId, Option<FeeRate>)],
        height: BlockHeight,
        time: Tai64,
    ) {
        if observations.is_empty() {
            return;
        }
        let mut rates = self.0.write();
        for &(asset, rate) in observations {
            let previous = rates.observed.get(&asset).copied();
            if previous.is_some_and(|(_, h)| h >= height) {
                continue
            }
            if let Some(target) = rates.targets.as_mut().and_then(|t| t.get_mut(&asset))
                && target.last_mint.is_none_or(|h| h < height)
            {
                let local = target
                    .effective(previous.map(|(r, _)| r), time)
                    .map(|(r, _)| r);
                if let Some(published) = rate {
                    // Keep the original, unrounded rate while this producer's prices are confirmed.
                    target.announced = local
                        .filter(|r| price(*r, published.1.get()) == Some(published.0));
                    target.announced_at_zero = None;
                } else {
                    target.announced_at_zero = local;
                }
                target.last_mint = Some(height);
            }
            if let Some(rate) = rate {
                rates.observed.insert(asset, (rate, height));
            }
        }
    }

    pub fn snapshot(&self, base: u64, time: Tai64) -> FeeAssetPrices {
        let rates = self.0.read();
        let published = |asset: &AssetId| {
            let &(rate, height) = rates.observed.get(asset)?;
            Some(FeeAssetPrice {
                rate,
                gas_price: rate.gas_price(base)?,
                observed: Some((rate, height)),
                announce: false,
            })
        };
        let Some(targets) = &rates.targets else {
            return rates
                .observed
                .keys()
                .filter_map(|id| Some((*id, published(id)?)))
                .collect()
        };
        targets
            .iter()
            .filter_map(|(id, target)| {
                let observed = rates.observed.get(id).copied();
                let (rate, announce) =
                    target.effective(observed.map(|(r, _)| r), time)?;
                let gas_price = price(rate, base)?;
                let effective = match (NonZeroU64::new(gas_price), NonZeroU64::new(base))
                {
                    (Some(asset), Some(base)) => FeeRate(asset.get(), base),
                    _ => observed.map_or(FeeRate(1, NonZeroU64::MIN), |(rate, _)| rate),
                };
                Some((
                    *id,
                    FeeAssetPrice {
                        rate: effective,
                        gas_price,
                        observed,
                        announce: announce
                            && (base != 0 || target.announced_at_zero != Some(rate)),
                    },
                ))
            })
            .collect()
    }
}

pub(crate) fn observations(
    block: &fuel_core_types::blockchain::block::Block,
) -> Vec<(AssetId, Option<FeeRate>)> {
    use fuel_core_types::fuel_tx::{
        Transaction,
        field::{
            MintAssetId,
            MintGasPrice,
        },
    };
    let mut mints = block
        .transactions()
        .iter()
        .rev()
        .map_while(Transaction::as_mint);
    let base = mints.next().and_then(|m| NonZeroU64::new(*m.gas_price()));
    mints
        .map(|m| (*m.mint_asset_id(), base.map(|b| FeeRate(*m.gas_price(), b))))
        .collect()
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "a u128 times a u64 plus the positive u128 denominator fits in U256"
)]
fn price(rate: Ratio<u128>, base: u64) -> Option<u64> {
    let (numerator, denominator) = rate.into_raw();
    let product = U256::from(numerator) * U256::from(base);
    let divisor = U256::from(denominator);
    ((product + divisor - 1) / divisor).try_into().ok()
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "two u128 factors and a u32 margin fit in U512"
)]
fn changed(rate: Ratio<u128>, old: Ratio<u128>, threshold_bps: u32) -> bool {
    let (new_asset, new_base) = rate.into_raw();
    let (old_asset, old_base) = old.into_raw();
    let target = U512::from(new_asset) * U512::from(old_base);
    let previous = U512::from(new_base) * U512::from(old_asset);
    let difference = core::cmp::max(target, previous) - core::cmp::min(target, previous);
    difference * 10_000 > previous * threshold_bps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_rate_changes_apply_even_with_a_feed_threshold() {
        let fixed = AssetId::from([1; 32]);
        let market = feed::Asset {
            feed_asset_id: AssetId::default(),
            decimals: 9,
        };
        let feed = feed::Config {
            contract_id: Default::default(),
            base: market.clone(),
            assets: [(AssetId::from([2; 32]), market)].into(),
            margin_bps: 2500,
            threshold_bps: 500,
            max_age_secs: 300,
        };
        let rates = FeeAssetRates::new(
            true,
            &[(fixed, 101.try_into().unwrap())].into(),
            Some(&feed),
            [(fixed, (FeeRate(100, NonZeroU64::MIN), 1.into()))].into(),
        );
        let price = rates.snapshot(1, Tai64::UNIX_EPOCH)[&fixed];
        assert!(price.announce);
        assert_eq!(price.gas_price, 101);
    }

    #[test]
    fn announcements_follow_fresh_targets_across_free_and_overflow_blocks() {
        let asset = AssetId::from([7; 32]);
        let static_rates = [(asset, 2.try_into().unwrap())].into();
        let rates = FeeAssetRates::new(true, &static_rates, None, Default::default());
        let now = Tai64::from_unix(100);
        let snapshot = |base| rates.snapshot(base, now).get(&asset).copied();
        assert!(snapshot(0).unwrap().announce);
        rates.observe(&[(asset, None)], 1.into(), now);
        assert!(!snapshot(0).unwrap().announce);
        assert!(snapshot(0).unwrap().observed.is_none());
        assert!(snapshot(u64::MAX).is_none());
        assert!(snapshot(10).unwrap().announce);
        rates.observe(
            &[(asset, Some(FeeRate(20, 10.try_into().unwrap())))],
            2.into(),
            now,
        );
        let set_target = |rate, valid_at| {
            let mut state = rates.0.write();
            let target = state.targets.as_mut().unwrap().get_mut(&asset).unwrap();
            target.threshold_bps = 500;
            target.rate = Some(rate);
            target.valid_at = Some(valid_at);
        };
        set_target(Ratio::new(21, 10), 90..=100);
        assert!(!snapshot(10).unwrap().announce); // exactly 5%
        set_target(Ratio::new(43, 20), 100..=105);
        let updated = snapshot(10).unwrap();
        assert!(updated.announce);
        assert_eq!(updated.gas_price, 22);
        assert!(!rates.snapshot(10, Tai64::from_unix(99))[&asset].announce);
        set_target(Ratio::new(43, 20), 90..=99);
        assert_eq!(snapshot(10).unwrap().gas_price, 20);
        assert!(!snapshot(10).unwrap().announce);
        set_target(Ratio::new(3, 2), 90..=100);
        assert_eq!(snapshot(3).unwrap().gas_price, 5);
        rates.observe(
            &[(asset, Some(FeeRate(5, 3.try_into().unwrap())))],
            3.into(),
            now,
        );
        assert_eq!(snapshot(100).unwrap().gas_price, 150); // retain the unrounded producer rate
        assert!(!snapshot(100).unwrap().announce);
    }
}
