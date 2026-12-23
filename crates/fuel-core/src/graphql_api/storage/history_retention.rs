//! Persisted state for the offline history-retention prune (DEVOPS-1916).
//!
//! Two small tables back the client-facing retention contract:
//!
//! - [`HistoryRetentionMetadata`] stores the **actual cutoff height** (the first
//!   block height kept by the last offline prune). Heights below the cutoff are
//!   pruned; the cutoff height itself is retained.
//! - [`PrunedTransactions`] stores the tx id → block height for every
//!   transaction whose body/status was removed. It lets GraphQL tell a pruned
//!   transaction (named retention error) from one that never existed (`null`).

use crate::fuel_core_graphql_api::storage::Column;
use fuel_core_storage::{
    Error as StorageError,
    Mappable,
    Result as StorageResult,
    StorageAsRef,
    StorageInspect,
    blueprint::plain::Plain,
    codec::{
        postcard::Postcard,
        primitive::Primitive,
        raw::Raw,
    },
    structured_storage::TableWithBlueprint,
};
use fuel_core_types::{
    fuel_tx::Bytes32,
    fuel_types::BlockHeight,
};

/// Key of the persisted retention cutoff in [`HistoryRetentionMetadata`].
pub const HISTORY_RETENTION_CUTOFF_KEY: &str = "history_retention_cutoff";

/// Persisted retention cutoff: the first block height kept by the last offline
/// history prune.
pub struct HistoryRetentionMetadata;

impl Mappable for HistoryRetentionMetadata {
    type Key = str;
    type OwnedKey = String;
    type Value = BlockHeight;
    type OwnedValue = Self::Value;
}

impl TableWithBlueprint for HistoryRetentionMetadata {
    type Blueprint = Plain<Postcard, Primitive<4>>;
    type Column = Column;

    fn column() -> Self::Column {
        Self::Column::HistoryRetentionMetadata
    }
}

/// Marker for a transaction whose body and status were deleted by an offline
/// history prune. Maps the pruned transaction id to its original block height.
pub struct PrunedTransactions;

impl Mappable for PrunedTransactions {
    type Key = Self::OwnedKey;
    type OwnedKey = Bytes32;
    type Value = BlockHeight;
    type OwnedValue = Self::Value;
}

impl TableWithBlueprint for PrunedTransactions {
    type Blueprint = Plain<Raw, Primitive<4>>;
    type Column = Column;

    fn column() -> Self::Column {
        Self::Column::PrunedTransactions
    }
}

/// Persisted retention cutoff of `storage`, if any.
///
/// `None` means the database was never pruned by an image that stores the
/// cutoff (new database or pruned by an older image). Callers must treat it as
/// "cutoff unknown" and never return retention errors for it.
pub fn retention_cutoff<S>(storage: &S) -> StorageResult<Option<BlockHeight>>
where
    S: StorageInspect<HistoryRetentionMetadata, Error = StorageError>,
{
    Ok(storage
        .storage::<HistoryRetentionMetadata>()
        .get(HISTORY_RETENTION_CUTOFF_KEY)?
        .map(|cutoff| *cutoff))
}

/// Block height of a pruned transaction, if the transaction id was recorded by
/// an offline history prune.
pub fn pruned_transaction_height<S>(
    storage: &S,
    tx_id: &Bytes32,
) -> StorageResult<Option<BlockHeight>>
where
    S: StorageInspect<PrunedTransactions, Error = StorageError>,
{
    Ok(storage
        .storage::<PrunedTransactions>()
        .get(tx_id)?
        .map(|height| *height))
}
