use fuel_core_types::fuel_types::{
    AssetId,
    ContractId,
};
use std::{
    collections::BTreeMap,
    num::NonZeroU64,
};

#[derive(Clone, Debug, Default)]
pub struct Config {
    pub coinbase_recipient: Option<ContractId>,
    pub metrics: bool,
    /// Static rate in fee asset atomic units per base asset atomic unit.
    pub fee_asset_rates: BTreeMap<AssetId, NonZeroU64>,
}
