use fuel_core_types::{
    fuel_tx::AssetId,
    services::txpool::{
        FeeAssetPrices,
        FeeRate,
    },
};
use std::{
    cmp::{
        Ordering,
        Reverse,
    },
    collections::BTreeMap,
    fmt::Debug,
    time::SystemTime,
};

use fuel_core_types::fuel_tx::TxId;
use num_rational::Ratio;

use crate::storage::{
    RemovedTransactions,
    StorageData,
};

use super::{
    Constraints,
    SelectionAlgorithm,
};

#[cfg(test)]
use fuel_core_types::services::txpool::ArcPoolTx;

#[cfg(test)]
use std::collections::HashMap;

pub trait RatioTipGasSelectionAlgorithmStorage {
    type StorageIndex: Debug;

    fn get(&self, index: &Self::StorageIndex) -> Option<&StorageData>;

    fn get_dependents(
        &self,
        index: &Self::StorageIndex,
    ) -> impl Iterator<Item = Self::StorageIndex>;

    fn has_dependencies(&self, index: &Self::StorageIndex) -> bool;

    fn remove(&mut self, index: &Self::StorageIndex) -> Option<StorageData>;
}

pub type RatioTipGas = Ratio<u64>;

/// Key used to sort transactions by tip/gas ratio.
/// It first compares the tip/gas ratio, then the creation instant and finally the transaction id.
#[derive(Eq, PartialEq, Clone, Copy, Debug)]
pub struct Key {
    ratio: RatioTipGas,
    creation_instant: SystemTime,
    tx_id: TxId,
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        let cmp = self.ratio.cmp(&other.ratio);
        if cmp == Ordering::Equal {
            let instant_cmp = other.creation_instant.cmp(&self.creation_instant);
            if instant_cmp == Ordering::Equal {
                self.tx_id.cmp(&other.tx_id)
            } else {
                instant_cmp
            }
        } else {
            cmp
        }
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The selection algorithm that selects transactions based on the tip/gas ratio.
pub struct RatioTipGasSelection<S>
where
    S: RatioTipGasSelectionAlgorithmStorage,
{
    executable_transactions_sorted_tip_gas_ratio: BTreeMap<Reverse<Key>, S::StorageIndex>,
    rates: BTreeMap<AssetId, FeeRate>,
    new_executable_txs_notifier: tokio::sync::watch::Sender<()>,
}

impl<S> RatioTipGasSelection<S>
where
    S: RatioTipGasSelectionAlgorithmStorage,
{
    pub fn new(new_executable_txs_notifier: tokio::sync::watch::Sender<()>) -> Self {
        Self {
            executable_transactions_sorted_tip_gas_ratio: BTreeMap::new(),
            rates: Default::default(),
            new_executable_txs_notifier,
        }
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.executable_transactions_sorted_tip_gas_ratio.is_empty()
    }

    fn key(&self, store_entry: &StorageData) -> Key {
        let transaction = &store_entry.transaction;
        let tip = transaction.fee_asset().map_or(transaction.tip(), |asset| {
            self.rates.get(&asset).map_or_else(
                || transaction.base_asset_tip(),
                |rate| rate.base_units(transaction.tip()),
            )
        });
        let tip_gas_ratio =
            RatioTipGas::new(tip.saturating_add(1), transaction.max_gas());

        Key {
            ratio: tip_gas_ratio,
            creation_instant: store_entry.creation_instant,
            tx_id: transaction.id(),
        }
    }

    fn refresh_rates(&mut self, prices: &FeeAssetPrices, storage: &S) {
        let rates = prices
            .iter()
            .filter(|(_, p)| p.observed.is_some())
            .map(|(id, p)| (*id, p.rate))
            .collect();
        if self.rates == rates {
            return;
        }
        self.rates = rates;
        for id in std::mem::take(&mut self.executable_transactions_sorted_tip_gas_ratio)
            .into_values()
        {
            if let Some(entry) = storage.get(&id) {
                self.new_executable_transaction(id, entry);
            }
        }
    }

    fn on_removed_transaction_inner(&mut self, key: Key) {
        self.executable_transactions_sorted_tip_gas_ratio
            .remove(&Reverse(key));
    }

    #[cfg(test)]
    pub(crate) fn assert_integrity(&self, expected_txs: &[ArcPoolTx]) {
        let mut expected_txs: HashMap<TxId, ArcPoolTx> = expected_txs
            .iter()
            .map(|tx| (tx.id(), tx.clone()))
            .collect();
        for key in self.executable_transactions_sorted_tip_gas_ratio.keys() {
            expected_txs.remove(&key.0.tx_id).unwrap_or_else(|| {
                panic!(
                    "Transaction with id {:?} is not in the expected transactions.",
                    key.0.tx_id
                )
            });
        }
        assert!(
            expected_txs.is_empty(),
            "Some transactions are missing from the selection algorithm: {:?}",
            expected_txs.keys().collect::<Vec<_>>()
        );
    }
}

impl<S> SelectionAlgorithm for RatioTipGasSelection<S>
where
    S: RatioTipGasSelectionAlgorithmStorage,
{
    type Storage = S;
    type StorageIndex = S::StorageIndex;

    fn gather_best_txs(
        &mut self,
        constraints: Constraints,
        storage: &mut S,
    ) -> RemovedTransactions {
        self.refresh_rates(&constraints.fee_asset_prices, storage);
        let mut gas_left = constraints.max_gas;
        let mut space_left = constraints.maximum_block_size as usize;
        let mut nb_left = constraints.maximum_txs;
        let mut result = Vec::new();

        // Take iterate over all transactions with the highest tip/gas ratio. If transaction
        // fits in the gas limit select it and mark all its dependents to be promoted.
        // Do that until end of the list or gas limit is reached. If gas limit is not
        // reached, but we have promoted transactions we can start again from the beginning.
        // Otherwise, we can break the loop.
        // It is done in this way to minimize number of iteration of the list of executable
        // transactions.
        let mut add_new_executable = false;
        while gas_left > 0
            && nb_left > 0
            && space_left > 0
            && !self.executable_transactions_sorted_tip_gas_ratio.is_empty()
        {
            let mut clean_up_list = Vec::new();
            let mut transactions_to_remove = Vec::new();
            let mut transactions_to_promote = Vec::new();

            'outer: for (key, storage_id) in
                &self.executable_transactions_sorted_tip_gas_ratio
            {
                if nb_left == 0 || gas_left == 0 || space_left == 0 {
                    break;
                }

                let Some(stored_transaction) = storage.get(storage_id) else {
                    debug_assert!(
                        false,
                        "Transaction not found in the storage during `gather_best_txs`."
                    );
                    tracing::warn!(
                        "Transaction not found in the storage during `gather_best_txs`."
                    );
                    transactions_to_remove.push(*key);
                    continue
                };

                for input in stored_transaction.transaction.inputs() {
                    if let fuel_core_types::fuel_tx::Input::Contract(contract) = input
                        && constraints
                            .excluded_contracts
                            .contains(&contract.contract_id)
                    {
                        continue 'outer;
                    }
                }

                let tx = &stored_transaction.transaction;
                let minimum = match tx.fee_asset() {
                    None => constraints.minimal_gas_price,
                    Some(asset) => match constraints.fee_asset_prices.get(&asset) {
                        Some(price) if price.observed.is_some() => price.gas_price,
                        _ => continue,
                    },
                };
                let less_price = tx.asset_max_gas_price() < minimum;

                if less_price {
                    continue
                }

                let not_enough_gas = stored_transaction.transaction.max_gas() > gas_left;
                let too_big_tx =
                    stored_transaction.transaction.metered_bytes_size() > space_left;

                if not_enough_gas || too_big_tx {
                    continue
                }

                gas_left =
                    gas_left.saturating_sub(stored_transaction.transaction.max_gas());
                space_left = space_left
                    .saturating_sub(stored_transaction.transaction.metered_bytes_size());
                nb_left = nb_left.saturating_sub(1);

                let dependents = storage.get_dependents(storage_id).collect::<Vec<_>>();
                debug_assert!(!storage.has_dependencies(storage_id));
                let removed = storage.remove(storage_id).expect(
                    "We just get the transaction from the storage above, it should exist.",
                );
                clean_up_list.push(*key);
                result.push(removed);

                for dependent in dependents {
                    if !storage.has_dependencies(&dependent) {
                        transactions_to_promote.push(dependent);
                    }
                }
            }

            for remove in transactions_to_remove {
                let key = remove.0;
                self.on_removed_transaction_inner(key);
            }

            // If no transaction fits in the gas limit and no one to promote, we can break the loop
            if clean_up_list.is_empty() && transactions_to_promote.is_empty() {
                break;
            }

            for key in clean_up_list {
                let key = key.0;
                // Remove selected transactions from the sorted list
                self.on_removed_transaction_inner(key);
            }

            if transactions_to_promote.is_empty() {
                continue;
            }
            for promote in transactions_to_promote {
                let storage = storage.get(&promote).expect(
                    "We just get the dependent from the storage, it should exist.",
                );
                self.new_executable_transaction(promote, storage);
            }
            add_new_executable = true;
        }

        if add_new_executable {
            self.new_executable_txs_notifier.send_replace(());
        }

        result
    }

    fn new_executable_transaction(
        &mut self,
        storage_id: Self::StorageIndex,
        store_entry: &StorageData,
    ) {
        let key = self.key(store_entry);
        self.executable_transactions_sorted_tip_gas_ratio
            .insert(Reverse(key), storage_id);
    }

    fn get_less_worth_txs(&self) -> impl Iterator<Item = &Self::StorageIndex> {
        self.executable_transactions_sorted_tip_gas_ratio
            .values()
            .rev()
    }

    fn on_removed_transaction(&mut self, storage_entry: &StorageData) {
        let key = self.key(storage_entry);
        self.on_removed_transaction_inner(key)
    }

    fn number_of_executable_transactions(&self) -> usize {
        self.executable_transactions_sorted_tip_gas_ratio.len()
    }
}
