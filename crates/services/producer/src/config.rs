use fuel_core_types::{
    blockchain::header::{
        FEE_ASSET_STATE_TRANSITION_VERSION,
        StateTransitionBytecodeVersion,
    },
    fuel_types::{
        AssetId,
        ContractId,
    },
};
use std::{
    collections::BTreeMap,
    num::NonZeroU64,
};

#[derive(Clone, Debug, Default)]
pub struct Config {
    pub coinbase_recipient: Option<ContractId>,
    pub metrics: bool,
    /// Opt in to fee-asset transactions and price announcements on this node.
    pub enable_fee_assets: bool,
    /// Static rate in fee asset atomic units per base asset atomic unit.
    pub fee_asset_rates: BTreeMap<AssetId, NonZeroU64>,
}

impl Config {
    pub(crate) fn fee_assets_enabled_at(
        &self,
        version: StateTransitionBytecodeVersion,
    ) -> bool {
        self.enable_fee_assets && version >= FEE_ASSET_STATE_TRANSITION_VERSION
    }
}
