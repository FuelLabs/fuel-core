use std::sync::Arc;

use fuel_core_services::stream::BoxStream;
use fuel_core_storage::{
    PredicateStorageRequirements,
    Result as StorageResult,
};
use fuel_core_types::{
    blockchain::header::ConsensusParametersVersion,
    entities::{
        coins::coin::CompressedCoin,
        relayer::message::Message,
    },
    fuel_tx::{
        BlobId,
        Bytes32,
        ConsensusParameters,
        ContractId,
        Transaction,
        TxId,
        UtxoId,
    },
    fuel_types::Nonce,
    services::{
        block_importer::SharedImportResult,
        p2p::{
            GossipsubMessageAcceptance,
            GossipsubMessageInfo,
            NetworkData,
            PeerId,
        },
        transaction_status::{
            PreConfirmationStatus,
            TransactionStatus,
        },
    },
};
use tokio::sync::broadcast;

use crate::GasPrice;

pub use fuel_core_storage::transactional::AtomicView;
use fuel_core_types::services::transaction_status::statuses;

pub trait TxStatusManager: Send + Sync + 'static {
    fn status_update(&self, tx_id: TxId, tx_status: TransactionStatus);

    fn preconfirmations_update_listener(
        &self,
    ) -> broadcast::Receiver<(TxId, PreConfirmationStatus)>;

    fn squeezed_out_txs(&self, statuses: Vec<(TxId, statuses::SqueezedOut)>);
}

pub trait BlockImporter {
    /// Wait until the next block is available
    fn block_events(&self) -> BoxStream<SharedImportResult>;
}

/// Trait for getting the latest chain state info.
pub trait ChainStateInfoProvider: Send + Sync + 'static {
    /// Whether the active STF understands the FeeAsset transaction policy.
    fn fee_assets_enabled(&self) -> bool {
        false
    }

    /// Get latest consensus parameters.
    fn latest_consensus_parameters(
        &self,
    ) -> (ConsensusParametersVersion, Arc<ConsensusParameters>);
}

pub trait TxPoolPersistentStorage:
    Clone + PredicateStorageRequirements + Send + Sync + 'static
{
    /// Returns `true` if the transaction already is inside the storage.
    fn contains_tx(&self, tx_id: &TxId) -> StorageResult<bool>;

    /// Get the UTXO by its ID.
    fn utxo(&self, utxo_id: &UtxoId) -> StorageResult<Option<CompressedCoin>>;

    /// Check if the contract with the given ID exists.
    fn contract_exist(&self, contract_id: &ContractId) -> StorageResult<bool>;

    /// Check if the blob with the given ID exists.
    fn blob_exist(&self, blob_id: &BlobId) -> StorageResult<bool>;

    /// Get the message by its ID.
    fn message(&self, message_id: &Nonce) -> StorageResult<Option<Message>>;
}

/// Trait for getting gas price for the Tx Pool code to look up the gas price for a given block height
pub trait GasPriceProvider: Send + Sync + 'static {
    /// Atomic units per base asset atomic unit for a configured alternate asset.
    fn fee_asset_rate(
        &self,
        _asset_id: &fuel_core_types::fuel_types::AssetId,
        _base_price: u64,
    ) -> Option<fuel_core_types::services::txpool::FeeRate> {
        None
    }

    /// Calculate gas price for the next block.
    fn next_gas_price(&self) -> GasPrice;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WasmValidityError {
    /// Wasm support is not enabled.
    NotEnabled,
    /// The supposedly-uploaded wasm was not found.
    NotFound,
    /// The uploaded bytecode was found but it's is not valid wasm.
    NotValid,
}

pub trait WasmChecker: Send + Sync + 'static {
    fn validate_uploaded_wasm(
        &self,
        wasm_root: &Bytes32,
    ) -> Result<(), WasmValidityError>;
}

pub trait P2PSubscriptions {
    type GossipedTransaction: NetworkData<Transaction>;

    /// Creates a stream that is filled with the peer_id when they subscribe to
    /// our transactions gossip.
    fn subscribe_new_peers(&self) -> BoxStream<PeerId>;

    /// Creates a stream of next transactions gossiped from the network.
    fn gossiped_transaction_events(&self) -> BoxStream<Self::GossipedTransaction>;
}

pub trait NotifyP2P {
    /// Gossip broadcast a transaction inserted via API.
    fn broadcast_transaction(&self, transaction: Arc<Transaction>) -> anyhow::Result<()>;

    /// Report the validity of a transaction received from the network.
    fn notify_gossip_transaction_validity(
        &self,
        message_info: GossipsubMessageInfo,
        validity: GossipsubMessageAcceptance,
    ) -> anyhow::Result<()>;
}

#[async_trait::async_trait]
pub trait P2PRequests: NotifyP2P + Send + Sync + 'static {
    /// Asks the network to gather all tx ids of a specific peer
    async fn request_tx_ids(&self, peer_id: PeerId) -> anyhow::Result<Vec<TxId>>;

    /// Asks the network to gather specific transactions from a specific peer
    async fn request_txs(
        &self,
        peer_id: PeerId,
        tx_ids: Vec<TxId>,
    ) -> anyhow::Result<Vec<Option<Transaction>>>;
}
