//! Offline history retention prune (DEVOPS-1916) — delete scope **B**.
//!
//! Deletes GraphQL/offchain historical data **and** aged onchain `FuelBlocks` /
//! `Transactions` / sealed consensus older than the retention window.
//!
//! Keeps live validation state: Coins / Contracts* / Messages / UTXO.
//! Keeps `ProcessedTransactions` (dup detect) and block-merkle leaf data so the
//! tip merkle root stays valid (`FuelBlocks` is Merklized and forbids Storage
//! remove — body bytes are deleted via raw column ops).
//!
//! **Boot / PoA:** Never deletes the chain genesis block or onchain
//! `FuelBlocks` / `SealedBlockConsensus` below the retention bound. PoA header
//! continuity from genesis through that bound is required for `fuel-core run`
//! on a restored pruned DB. Aged **transactions** and offchain history below
//! the bound are still removed (scope B).
//!
//! Does **not** replace `--db-prune` (full RocksDB destroy + regenesis).
//! Full Archive nodes must leave history retention disabled.

use crate::{
    database::{
        Database,
        database_description::{
            off_chain::OffChain,
            on_chain::OnChain,
        },
    },
    fuel_core_graphql_api::storage::{
        history_retention::{
            HISTORY_RETENTION_CUTOFF_KEY,
            HistoryRetentionMetadata,
            PrunedTransactions,
            retention_cutoff,
        },
        old::{
            OldFuelBlockConsensus,
            OldFuelBlocks,
            OldTransactions,
        },
        transactions::{
            OwnedTransactionIndexKey,
            OwnedTransactions,
            TransactionStatuses,
        },
    },
};
use fuel_core_storage::{
    Result as StorageResult,
    StorageAsMut,
    StorageAsRef,
    iter::{
        IterDirection,
        IteratorOverTable,
    },
    kv_store::{
        StorageColumn,
        WriteOperation,
    },
    tables::{
        FuelBlocks,
        SealedBlockConsensus,
        Transactions,
    },
    transactional::{
        Changes,
        ConflictPolicy,
        StorageChanges,
        StorageTransaction,
    },
};
use fuel_core_types::{
    fuel_tx::Bytes32,
    fuel_types::BlockHeight,
    tai64::Tai64,
};
use std::time::{
    Duration,
    Instant,
};

/// How many block heights to delete per RocksDB commit.
const DELETE_BATCH_HEIGHTS: usize = 64;

/// How many index/status keys to delete per RocksDB commit.
const DELETE_BATCH_KEYS: usize = DELETE_BATCH_HEIGHTS.saturating_mul(16);

/// Minimum time between progress log lines for one prune phase.
const PROGRESS_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// Default RocksDB cache capacity (bytes) for the offline prune.
///
/// This is per database (`on_chain`, `off_chain`, ...): block cache and row cache
/// each take one third. A tiny cache makes every point read re-fetch index and
/// filter blocks from disk, which dominates wall time on network volumes.
pub const DEFAULT_PRUNE_CACHE_CAPACITY: usize = 4 * 1024 * 1024 * 1024;

fn count(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// Periodic progress logger for one scan or delete phase of the prune.
///
/// Logs a start line, one line per [`PROGRESS_LOG_INTERVAL`], and a finish line.
/// The prune is otherwise silent for days on a large database.
struct PhaseProgress {
    phase: &'static str,
    total: Option<u64>,
    processed: u64,
    deleted: u64,
    started: Instant,
    last_log: Instant,
}

impl PhaseProgress {
    fn start(phase: &'static str, total: Option<u64>) -> Self {
        tracing::info!(phase, ?total, "History prune phase started");
        let now = Instant::now();
        Self {
            phase,
            total,
            processed: 0,
            deleted: 0,
            started: now,
            last_log: now,
        }
    }

    /// Records `processed` rows scanned and `deleted` rows removed since the last call.
    /// `at` is the current block height, when the phase walks heights.
    fn tick(&mut self, processed: u64, deleted: u64, at: Option<BlockHeight>) {
        self.processed = self.processed.saturating_add(processed);
        self.deleted = self.deleted.saturating_add(deleted);
        if self.last_log.elapsed() < PROGRESS_LOG_INTERVAL {
            return;
        }
        self.last_log = Instant::now();
        let elapsed_secs = self.started.elapsed().as_secs();
        let rate_per_sec = self.processed.checked_div(elapsed_secs).unwrap_or(0);
        let eta_secs = self.total.and_then(|total| {
            total
                .saturating_sub(self.processed)
                .checked_div(rate_per_sec)
        });
        tracing::info!(
            phase = self.phase,
            processed = self.processed,
            total = ?self.total,
            deleted = self.deleted,
            at_height = ?at,
            elapsed_secs,
            rate_per_sec,
            eta_secs = ?eta_secs,
            "History prune progress"
        );
    }

    fn finish(self) {
        tracing::info!(
            phase = self.phase,
            processed = self.processed,
            deleted = self.deleted,
            elapsed_secs = self.started.elapsed().as_secs(),
            "History prune phase finished"
        );
    }
}

/// Summary of an offline history prune (scope B).
///
/// `deleted_*` counters are delete operations issued. Deletes are blind (no read
/// before delete), so a key that was already gone is still counted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryPruneReport {
    /// Actual retention cutoff: the first kept block height, persisted in the
    /// off-chain DB metadata. Deleted heights are `< prune_before`; the height
    /// equal to `prune_before` is retained. Never moves backwards across prunes.
    pub prune_before: Option<BlockHeight>,
    pub deleted_transaction_statuses: u64,
    pub deleted_block_id_index: u64,
    pub deleted_owned_transactions: u64,
    pub deleted_old_blocks: u64,
    pub deleted_old_consensus: u64,
    pub deleted_old_transactions: u64,
    pub deleted_onchain_transactions: u64,
    pub deleted_onchain_blocks: u64,
    pub deleted_onchain_consensus: u64,
}

/// Format a retention duration for operator-facing / GraphQL errors.
///
/// Prefers day/hour suffix when the value is an exact multiple; otherwise seconds.
pub fn format_retention_duration(retention: Duration) -> String {
    let secs = retention.as_secs();
    const DAY: u64 = 86_400;
    const HOUR: u64 = 3_600;
    if secs > 0 && secs.checked_rem(DAY) == Some(0) {
        let days = secs.checked_div(DAY).expect("DAY is non-zero");
        format!("{days}d")
    } else if secs > 0 && secs.checked_rem(HOUR) == Some(0) {
        let hours = secs.checked_div(HOUR).expect("HOUR is non-zero");
        format!("{hours}h")
    } else {
        format!("{secs}s")
    }
}

/// Cutoff timestamp: entries with `time < cutoff` are outside the retention window.
pub fn cutoff_time(now: Tai64, retention: Duration) -> Tai64 {
    Tai64(now.0.saturating_sub(retention.as_secs()))
}

/// Persisted retention cutoff (the first kept block height) of `off_chain`.
///
/// `None` when the database has no stored cutoff: it was never pruned, or it
/// was pruned by an older image that did not persist the cutoff. Callers must
/// treat this as "cutoff unknown" and return `null` for missing blocks/txs
/// instead of a retention error they cannot prove.
pub fn stored_cutoff(
    off_chain: &Database<OffChain>,
) -> StorageResult<Option<BlockHeight>> {
    retention_cutoff(off_chain)
}

/// Persists the actual cutoff height in the off-chain DB metadata.
fn store_cutoff(
    off_chain: &Database<OffChain>,
    cutoff: BlockHeight,
) -> StorageResult<()> {
    let mut transaction = StorageTransaction::transaction(
        off_chain.as_ref(),
        ConflictPolicy::Overwrite,
        Default::default(),
    );
    transaction
        .storage_as_mut::<HistoryRetentionMetadata>()
        .insert(HISTORY_RETENTION_CUTOFF_KEY, &cutoff)?;
    let changes: Changes = transaction.into_changes();
    off_chain
        .data
        .commit_changes(None, StorageChanges::Changes(changes))?;
    Ok(())
}

/// Compacts the off-chain owner-tx index column so deleted keys and their
/// tombstones are dropped from the on-disk SST files. No-op for in-memory DBs.
pub(crate) fn compact_owner_index(off_chain: &Database<OffChain>) {
    use crate::fuel_core_graphql_api::storage::Column as OffChainColumn;

    off_chain
        .data
        .compact_column(OffChainColumn::TransactionsByOwnerBlockIdx);
}

/// Latest on-chain block height from stored `FuelBlocks`, if any.
pub fn on_chain_tip_height(
    on_chain: &Database<OnChain>,
) -> StorageResult<Option<BlockHeight>> {
    on_chain
        .iter_all_keys::<FuelBlocks>(Some(IterDirection::Reverse))
        .next()
        .transpose()
}

/// Never prune through the chain tip (needed for block production / parent lookup).
fn cap_prune_before_respecting_tip(
    prune_before: BlockHeight,
    tip: BlockHeight,
) -> BlockHeight {
    if prune_before > tip {
        tip
    } else {
        prune_before
    }
}

/// First onchain block height (genesis), if the chain is non-empty.
pub fn chain_genesis_height(
    on_chain: &Database<OnChain>,
) -> StorageResult<Option<BlockHeight>> {
    on_chain
        .iter_all_keys::<FuelBlocks>(Some(IterDirection::Forward))
        .next()
        .transpose()
}

/// Exclusive prune bound must stay strictly above genesis so height 0 is never in-range.
fn cap_prune_before_respecting_genesis(
    prune_before: BlockHeight,
    genesis: BlockHeight,
) -> BlockHeight {
    let min_exclusive = BlockHeight::from(u32::from(genesis).saturating_add(1));
    if prune_before < min_exclusive {
        min_exclusive
    } else {
        prune_before
    }
}

/// Onchain block bodies + PoA consensus below `prune_before` stay for boot/sync.
fn preserves_onchain_block_for_boot(
    height: BlockHeight,
    genesis: BlockHeight,
    prune_before: BlockHeight,
) -> bool {
    height >= genesis && height < prune_before
}

/// Exclusive upper bound from a height whose header is older than `cutoff`.
fn height_after_old_block(height: BlockHeight) -> BlockHeight {
    BlockHeight::from(u32::from(height).saturating_add(1))
}

fn merge_prune_before(
    a: Option<BlockHeight>,
    b: Option<BlockHeight>,
) -> Option<BlockHeight> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x > y { x } else { y }),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Find exclusive upper bound of heights to prune from onchain headers.
///
/// Returns `Some(h)` meaning delete history for all heights `< h`.
/// Returns `None` when nothing is older than `cutoff` (or the chain is empty).
/// The tip block is always kept.
pub fn prune_before_height(
    on_chain: &Database<OnChain>,
    cutoff: Tai64,
) -> StorageResult<Option<BlockHeight>> {
    let mut prune_before: Option<BlockHeight> = None;
    let mut tip: Option<BlockHeight> = None;
    let mut progress = PhaseProgress::start("scan_onchain_headers", None);
    for result in on_chain.iter_all::<FuelBlocks>(Some(IterDirection::Forward)) {
        let (height, block) = result?;
        progress.tick(1, 0, Some(height));
        tip = Some(height);
        if block.header().time() < cutoff {
            prune_before = Some(height_after_old_block(height));
        } else {
            break;
        }
    }
    progress.finish();
    let Some(tip) = tip else {
        return Ok(None);
    };
    Ok(prune_before.map(|before| cap_prune_before_respecting_tip(before, tip)))
}

/// Offchain `Old*` can retain pre-regenesis history absent from onchain `FuelBlocks`.
///
/// Uses a **contiguous height prefix** scan (same shape as `prune_before_height`).
/// Stops at the first in-window block or a gap in heights — an isolated high
/// `OldFuelBlocks` row with an ancient timestamp must not widen onchain deletes.
pub fn prune_before_from_offchain_history(
    off_chain: &Database<OffChain>,
    cutoff: Tai64,
) -> StorageResult<Option<BlockHeight>> {
    let mut prune_before: Option<BlockHeight> = None;
    let mut expected: Option<BlockHeight> = None;
    let mut progress = PhaseProgress::start("scan_offchain_old_blocks", None);
    for result in off_chain.iter_all::<OldFuelBlocks>(Some(IterDirection::Forward)) {
        let (height, block) = result?;
        progress.tick(1, 0, Some(height));
        if let Some(next) = expected
            && height != next
        {
            break;
        }
        if block.header().time() < cutoff {
            prune_before = Some(height_after_old_block(height));
            expected = Some(height_after_old_block(height));
        } else {
            break;
        }
    }
    progress.finish();

    Ok(prune_before)
}

/// Resume partial prune: owned-tx index rows pointing at pruned onchain blocks.
///
/// The prune removes a contiguous prefix of `FuelBlocks`, so a height is orphaned
/// exactly when it is below the lowest `FuelBlocks` key still stored. Comparing
/// against that bound replaces one random `FuelBlocks` read per index row, which
/// was latency-bound on network volumes.
pub fn prune_before_from_owned_index_gaps(
    on_chain: &Database<OnChain>,
    off_chain: &Database<OffChain>,
    tip: BlockHeight,
) -> StorageResult<Option<BlockHeight>> {
    let Some(first_onchain_height) = on_chain
        .iter_all_keys::<FuelBlocks>(Some(IterDirection::Forward))
        .next()
        .transpose()?
    else {
        return Ok(None);
    };
    let orphan_below = if first_onchain_height < tip {
        first_onchain_height
    } else {
        tip
    };

    let mut max_orphan_height: Option<BlockHeight> = None;
    let mut progress = PhaseProgress::start("scan_owned_index", None);
    for result in
        off_chain.iter_all_keys::<OwnedTransactions>(Some(IterDirection::Forward))
    {
        let key = result?;
        progress.tick(1, 0, Some(key.block_height));
        if key.block_height >= orphan_below {
            continue;
        }
        max_orphan_height = max_orphan_height.map_or(Some(key.block_height), |m| {
            Some(if key.block_height > m {
                key.block_height
            } else {
                m
            })
        });
    }
    progress.finish();
    Ok(max_orphan_height.map(height_after_old_block))
}

/// Resolve exclusive prune bound from headers, offchain history, and resume gaps.
pub fn resolve_prune_before(
    on_chain: &Database<OnChain>,
    off_chain: &Database<OffChain>,
    cutoff: Tai64,
) -> StorageResult<Option<BlockHeight>> {
    let tip = on_chain_tip_height(on_chain)?;
    let mut prune_before = merge_prune_before(
        prune_before_height(on_chain, cutoff)?,
        prune_before_from_offchain_history(off_chain, cutoff)?,
    );
    if let Some(tip) = tip {
        if let Some(ref mut before) = prune_before {
            *before = cap_prune_before_respecting_tip(*before, tip);
        }
        prune_before = merge_prune_before(
            prune_before,
            prune_before_from_owned_index_gaps(on_chain, off_chain, tip)?,
        );
        if let Some(ref mut before) = prune_before {
            *before = cap_prune_before_respecting_tip(*before, tip);
        }
    }
    if let Some(genesis) = chain_genesis_height(on_chain)?
        && let Some(ref mut before) = prune_before
    {
        *before = cap_prune_before_respecting_genesis(*before, genesis);
    }
    Ok(prune_before)
}

/// Delete offchain + aged onchain history for heights `< prune_before` (scope B).
///
/// Does not touch Coins / Contracts* / Messages / UTXO / ProcessedTransactions.
/// Metadata / latest indexed height is unchanged.
pub fn prune_history(
    on_chain: &mut Database<OnChain>,
    off_chain: &mut Database<OffChain>,
    prune_before: BlockHeight,
    cutoff: Tai64,
) -> StorageResult<HistoryPruneReport> {
    // The cutoff never moves backwards: a resumed prune, or a later prune with
    // a wider `--history-retention`, keeps the highest stored cutoff.
    let previous_cutoff = stored_cutoff(off_chain)?;
    let actual_cutoff = previous_cutoff.map_or(prune_before, |previous| {
        if previous > prune_before {
            previous
        } else {
            prune_before
        }
    });
    let mut report = HistoryPruneReport {
        prune_before: Some(actual_cutoff),
        ..Default::default()
    };

    // Persist the cutoff before any delete. If the prune stops part way, data
    // missing below the cutoff is reported as pruned (not unknown), and a re-run
    // resumes from disk state with the same or a higher cutoff.
    store_cutoff(off_chain, actual_cutoff)?;

    let genesis = chain_genesis_height(on_chain)?;
    let heights: Vec<BlockHeight> = on_chain
        .iter_all_keys::<FuelBlocks>(Some(IterDirection::Forward))
        .take_while(|result| match result {
            Ok(height) => *height < prune_before,
            Err(_) => true,
        })
        .collect::<StorageResult<Vec<_>>>()?;

    let mut progress = PhaseProgress::start("delete_blocks", Some(count(heights.len())));
    for chunk in heights.chunks(DELETE_BATCH_HEIGHTS) {
        let before = report.deleted_onchain_blocks;
        prune_height_batch(
            on_chain,
            off_chain,
            chunk,
            genesis,
            prune_before,
            &mut report,
        )?;
        progress.tick(
            count(chunk.len()),
            report.deleted_onchain_blocks.saturating_sub(before),
            chunk.last().copied(),
        );
    }
    progress.finish();

    prune_offchain_history_by_cutoff(
        off_chain,
        cutoff,
        prune_before,
        genesis,
        &mut report,
    )?;
    prune_stale_transaction_statuses(
        off_chain,
        cutoff,
        prune_before,
        genesis,
        &mut report,
    )?;

    report.deleted_owned_transactions = report.deleted_owned_transactions.saturating_add(
        prune_owned_transactions_before(off_chain, prune_before, genesis)?,
    );

    // Drop the deleted owner-index keys/tombstones from the SST files so
    // `transactionsByOwner` and `archive backup` do not keep paying for them.
    compact_owner_index(off_chain);

    Ok(report)
}

/// Backward-compatible alias used by earlier scaffolding.
pub fn prune_offchain_history(
    on_chain: &mut Database<OnChain>,
    off_chain: &mut Database<OffChain>,
    prune_before: BlockHeight,
    cutoff: Tai64,
) -> StorageResult<HistoryPruneReport> {
    prune_history(on_chain, off_chain, prune_before, cutoff)
}

/// Deletes offchain `Old*` / indexes / statuses for blocks outside retention
/// that were not walked via onchain `FuelBlocks` (e.g. pre-regenesis history).
fn prune_offchain_history_by_cutoff(
    off_chain: &mut Database<OffChain>,
    cutoff: Tai64,
    prune_before: BlockHeight,
    genesis: Option<BlockHeight>,
    report: &mut HistoryPruneReport,
) -> StorageResult<()> {
    let off_chain: &Database<OffChain> = off_chain;
    let mut progress = PhaseProgress::start("sweep_old_offchain_blocks", None);
    let mut batch: Vec<BlockHeight> = Vec::with_capacity(DELETE_BATCH_HEIGHTS);

    // Stream the scan and delete in batches; collecting every stale height first
    // would delay all deletes behind a full table scan.
    for result in off_chain.iter_all::<OldFuelBlocks>(Some(IterDirection::Forward)) {
        let (height, block) = result?;
        let is_boot_genesis = genesis.is_some_and(|g| height == g);
        let is_stale =
            !is_boot_genesis && height < prune_before && block.header().time() < cutoff;
        progress.tick(1, 0, Some(height));
        if is_stale {
            batch.push(height);
        }
        if batch.len() >= DELETE_BATCH_HEIGHTS {
            let before = report.deleted_old_blocks;
            prune_offchain_height_batch(off_chain, &batch, report)?;
            progress.tick(
                0,
                report.deleted_old_blocks.saturating_sub(before),
                Some(height),
            );
            batch.clear();
        }
    }
    if !batch.is_empty() {
        let before = report.deleted_old_blocks;
        prune_offchain_height_batch(off_chain, &batch, report)?;
        progress.tick(0, report.deleted_old_blocks.saturating_sub(before), None);
    }
    progress.finish();

    Ok(())
}

/// Outcome of checking one transaction status against the retention window.
enum PruneTransactionStatus {
    Keep,
    /// Outside the window; the transaction's block height is known.
    Remove {
        height: BlockHeight,
    },
    /// Outside the window but never included in a block (`Submitted`).
    RemoveWithoutHeight,
}

fn prune_transaction_status(
    status: &fuel_core_types::services::transaction_status::TransactionExecutionStatus,
    cutoff: Tai64,
    prune_before: BlockHeight,
    genesis: Option<BlockHeight>,
) -> PruneTransactionStatus {
    use fuel_core_types::services::transaction_status::TransactionExecutionStatus;
    let time = match status {
        TransactionExecutionStatus::Success { time, .. }
        | TransactionExecutionStatus::Failed { time, .. }
        | TransactionExecutionStatus::Submitted { time, .. } => *time,
        TransactionExecutionStatus::SqueezedOut { .. } => {
            return PruneTransactionStatus::Keep;
        }
    };
    if time >= cutoff {
        return PruneTransactionStatus::Keep;
    }
    match status {
        TransactionExecutionStatus::Success { block_height, .. }
        | TransactionExecutionStatus::Failed { block_height, .. } => {
            if genesis.is_some_and(|g| *block_height == g)
                || *block_height >= prune_before
            {
                PruneTransactionStatus::Keep
            } else {
                PruneTransactionStatus::Remove {
                    height: *block_height,
                }
            }
        }
        TransactionExecutionStatus::Submitted { .. } => {
            PruneTransactionStatus::RemoveWithoutHeight
        }
        TransactionExecutionStatus::SqueezedOut { .. } => PruneTransactionStatus::Keep,
    }
}

/// Delete aged statuses without `OldFuelBlocks` (`Submitted`, pre-regenesis leftovers).
/// Never removes statuses for blocks still retained at the tip.
fn prune_stale_transaction_statuses(
    off_chain: &mut Database<OffChain>,
    cutoff: Tai64,
    prune_before: BlockHeight,
    genesis: Option<BlockHeight>,
    report: &mut HistoryPruneReport,
) -> StorageResult<()> {
    let off_chain: &Database<OffChain> = off_chain;
    let mut progress = PhaseProgress::start("sweep_transaction_statuses", None);
    let mut batch: Vec<(Bytes32, Option<BlockHeight>)> =
        Vec::with_capacity(DELETE_BATCH_KEYS);

    // Stream the scan and delete in batches; the table is keyed by tx id, so this
    // is a full scan that cannot be bounded by height.
    for result in off_chain.iter_all::<TransactionStatuses>(Some(IterDirection::Forward))
    {
        let (tx_id, status) = result?;
        progress.tick(1, 0, None);
        match prune_transaction_status(&status, cutoff, prune_before, genesis) {
            PruneTransactionStatus::Keep => {}
            PruneTransactionStatus::Remove { height } => {
                batch.push((tx_id, Some(height)));
            }
            PruneTransactionStatus::RemoveWithoutHeight => batch.push((tx_id, None)),
        }
        if batch.len() >= DELETE_BATCH_KEYS {
            let before = report.deleted_transaction_statuses;
            delete_transaction_statuses(off_chain, &batch, report)?;
            progress.tick(
                0,
                report.deleted_transaction_statuses.saturating_sub(before),
                None,
            );
            batch.clear();
        }
    }
    if !batch.is_empty() {
        let before = report.deleted_transaction_statuses;
        delete_transaction_statuses(off_chain, &batch, report)?;
        progress.tick(
            0,
            report.deleted_transaction_statuses.saturating_sub(before),
            None,
        );
    }
    progress.finish();
    Ok(())
}

fn delete_transaction_statuses(
    off_chain: &Database<OffChain>,
    entries: &[(Bytes32, Option<BlockHeight>)],
    report: &mut HistoryPruneReport,
) -> StorageResult<()> {
    let mut transaction = StorageTransaction::transaction(
        off_chain.as_ref(),
        ConflictPolicy::Overwrite,
        Default::default(),
    );
    for (tx_id, height) in entries {
        transaction
            .storage_as_mut::<TransactionStatuses>()
            .remove(tx_id)?;
        report.deleted_transaction_statuses =
            report.deleted_transaction_statuses.saturating_add(1);
        if let Some(height) = height {
            // Remember tx id -> height so GraphQL tells pruned from unknown.
            transaction
                .storage_as_mut::<PrunedTransactions>()
                .insert(tx_id, height)?;
        }
    }
    off_chain
        .data
        .commit_changes(None, StorageChanges::Changes(transaction.into_changes()))?;
    Ok(())
}

fn prune_offchain_height_batch(
    off_chain: &Database<OffChain>,
    heights: &[BlockHeight],
    report: &mut HistoryPruneReport,
) -> StorageResult<()> {
    let mut block_snapshots = Vec::with_capacity(heights.len());
    for height in heights {
        let Some(block) = off_chain.storage::<OldFuelBlocks>().get(height)? else {
            continue;
        };
        block_snapshots.push((*height, block.into_owned()));
    }

    let mut transaction = StorageTransaction::transaction(
        off_chain.as_ref(),
        ConflictPolicy::Overwrite,
        Default::default(),
    );

    // Blind deletes: `take` would read every key first, and those random reads
    // dominate wall time on network volumes. Counters count delete operations.
    for (height, block) in &block_snapshots {
        for tx_id in block.transactions() {
            transaction
                .storage_as_mut::<TransactionStatuses>()
                .remove(tx_id)?;
            report.deleted_transaction_statuses =
                report.deleted_transaction_statuses.saturating_add(1);
            transaction
                .storage_as_mut::<OldTransactions>()
                .remove(tx_id)?;
            report.deleted_old_transactions =
                report.deleted_old_transactions.saturating_add(1);
            transaction
                .storage_as_mut::<PrunedTransactions>()
                .insert(tx_id, height)?;
        }

        // Keep `FuelBlockIdsToHeights` so a pruned block id still resolves to
        // its height (and then gets the named retention error).
        transaction
            .storage_as_mut::<OldFuelBlocks>()
            .remove(height)?;
        report.deleted_old_blocks = report.deleted_old_blocks.saturating_add(1);

        transaction
            .storage_as_mut::<OldFuelBlockConsensus>()
            .remove(height)?;
        report.deleted_old_consensus = report.deleted_old_consensus.saturating_add(1);
    }

    off_chain
        .data
        .commit_changes(None, StorageChanges::Changes(transaction.into_changes()))?;

    Ok(())
}

fn prune_height_batch(
    on_chain: &mut Database<OnChain>,
    off_chain: &mut Database<OffChain>,
    heights: &[BlockHeight],
    genesis: Option<BlockHeight>,
    prune_before: BlockHeight,
    report: &mut HistoryPruneReport,
) -> StorageResult<()> {
    // Snapshot block bodies + tx ids before mutating onchain.
    let mut block_snapshots = Vec::with_capacity(heights.len());
    for height in heights {
        let Some(block) = on_chain.storage::<FuelBlocks>().get(height)? else {
            continue;
        };
        block_snapshots.push((*height, block.into_owned()));
    }

    // --- Offchain deletes ---
    {
        let mut transaction = StorageTransaction::transaction(
            off_chain.as_ref(),
            ConflictPolicy::Overwrite,
            Default::default(),
        );

        for (height, block) in &block_snapshots {
            let is_genesis = genesis.is_some_and(|g| *height == g);
            let preserve_block_for_boot = genesis.is_some_and(|g| {
                preserves_onchain_block_for_boot(*height, g, prune_before)
            });

            if !is_genesis {
                for tx_id in block.transactions() {
                    transaction
                        .storage_as_mut::<TransactionStatuses>()
                        .remove(tx_id)?;
                    report.deleted_transaction_statuses =
                        report.deleted_transaction_statuses.saturating_add(1);
                    transaction
                        .storage_as_mut::<OldTransactions>()
                        .remove(tx_id)?;
                    report.deleted_old_transactions =
                        report.deleted_old_transactions.saturating_add(1);
                    // Remember tx id -> height so GraphQL tells pruned from unknown.
                    transaction
                        .storage_as_mut::<PrunedTransactions>()
                        .insert(tx_id, height)?;
                }
            }

            if !is_genesis && !preserve_block_for_boot {
                transaction
                    .storage_as_mut::<OldFuelBlocks>()
                    .remove(height)?;
                report.deleted_old_blocks = report.deleted_old_blocks.saturating_add(1);

                transaction
                    .storage_as_mut::<OldFuelBlockConsensus>()
                    .remove(height)?;
                report.deleted_old_consensus =
                    report.deleted_old_consensus.saturating_add(1);
            }
        }

        // Bypass Modifiable height-linking: historical deletes must not advance metadata.
        off_chain
            .data
            .commit_changes(None, StorageChanges::Changes(transaction.into_changes()))?;
    }

    // --- Onchain deletes (scope B) ---
    {
        let mut transaction = StorageTransaction::transaction(
            on_chain.as_ref(),
            ConflictPolicy::Overwrite,
            Default::default(),
        );

        let mut fuel_blocks_to_remove: Vec<BlockHeight> = Vec::new();

        for (height, block) in &block_snapshots {
            let is_genesis = genesis.is_some_and(|g| *height == g);
            let preserve_block_for_boot = genesis.is_some_and(|g| {
                preserves_onchain_block_for_boot(*height, g, prune_before)
            });

            if !is_genesis {
                for tx_id in block.transactions() {
                    transaction.storage_as_mut::<Transactions>().remove(tx_id)?;
                    report.deleted_onchain_transactions =
                        report.deleted_onchain_transactions.saturating_add(1);
                }
            }

            if preserve_block_for_boot {
                continue;
            }

            transaction
                .storage_as_mut::<SealedBlockConsensus>()
                .remove(height)?;
            report.deleted_onchain_consensus =
                report.deleted_onchain_consensus.saturating_add(1);
            fuel_blocks_to_remove.push(*height);
        }

        let mut changes: Changes = transaction.into_changes();

        // FuelBlocks is Merklized: Storage remove is forbidden. Delete body bytes
        // via raw column ops; leave FuelBlockMerkleData + Latest metadata intact.
        if !fuel_blocks_to_remove.is_empty() {
            let fuel_blocks_col = fuel_core_storage::column::Column::FuelBlocks.id();
            let block_entries = changes.entry(fuel_blocks_col).or_default();
            for height in fuel_blocks_to_remove {
                let key = height.to_be_bytes().to_vec().into();
                block_entries.insert(key, WriteOperation::Remove);
                report.deleted_onchain_blocks =
                    report.deleted_onchain_blocks.saturating_add(1);
            }
        }

        on_chain
            .data
            .commit_changes(None, StorageChanges::Changes(changes))?;
    }

    Ok(())
}

fn prune_owned_transactions_before(
    off_chain: &mut Database<OffChain>,
    prune_before: BlockHeight,
    genesis: Option<BlockHeight>,
) -> StorageResult<u64> {
    let off_chain: &Database<OffChain> = off_chain;
    let mut progress = PhaseProgress::start("delete_owned_transactions", None);
    let mut batch: Vec<OwnedTransactionIndexKey> = Vec::with_capacity(DELETE_BATCH_KEYS);
    let mut deleted = 0u64;

    // Stream the scan: keys are ordered by owner, so matches are scattered and
    // the full key list can be billions of rows. Never hold it in memory.
    for result in
        off_chain.iter_all_keys::<OwnedTransactions>(Some(IterDirection::Forward))
    {
        let key = result?;
        progress.tick(1, 0, Some(key.block_height));
        if key.block_height < prune_before
            && genesis.is_none_or(|g| key.block_height != g)
        {
            batch.push(key);
        }
        if batch.len() >= DELETE_BATCH_KEYS {
            let batch_deleted = delete_owned_transactions(off_chain, &batch)?;
            deleted = deleted.saturating_add(batch_deleted);
            progress.tick(0, batch_deleted, None);
            batch.clear();
        }
    }
    if !batch.is_empty() {
        let batch_deleted = delete_owned_transactions(off_chain, &batch)?;
        deleted = deleted.saturating_add(batch_deleted);
        progress.tick(0, batch_deleted, None);
    }
    progress.finish();
    Ok(deleted)
}

fn delete_owned_transactions(
    off_chain: &Database<OffChain>,
    keys: &[OwnedTransactionIndexKey],
) -> StorageResult<u64> {
    let mut transaction = StorageTransaction::transaction(
        off_chain.as_ref(),
        ConflictPolicy::Overwrite,
        Default::default(),
    );
    for key in keys {
        transaction
            .storage_as_mut::<OwnedTransactions>()
            .remove(key)?;
    }
    let deleted = count(keys.len());
    off_chain
        .data
        .commit_changes(None, StorageChanges::Changes(transaction.into_changes()))?;
    Ok(deleted)
}

/// GraphQL / API error message when status/receipts fall outside retention.
pub fn retention_window_error_message(retention: Duration) -> String {
    format!(
        "Transaction status outside history retention window ({})",
        format_retention_duration(retention)
    )
}

/// GraphQL / API error when a tx body was pruned by history retention.
pub fn retention_transaction_error_message(retention: Duration) -> String {
    format!(
        "Transaction outside history retention window ({})",
        format_retention_duration(retention)
    )
}

/// GraphQL / API error when a block was pruned by history retention.
pub fn retention_block_error_message(retention: Duration) -> String {
    format!(
        "Block outside history retention window ({})",
        format_retention_duration(retention)
    )
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use crate::fuel_core_graphql_api::storage::blocks::FuelBlockIdsToHeights;
    use fuel_core_storage::{
        StorageAsMut,
        StorageAsRef,
        tables::Coins,
        transactional::WriteTransaction,
    };
    use fuel_core_types::{
        blockchain::{
            block::CompressedBlock,
            header::BlockHeader,
        },
        entities::coins::coin::CompressedCoin,
        fuel_tx::{
            Bytes32,
            UtxoId,
        },
        services::transaction_status::TransactionExecutionStatus,
    };
    use std::sync::Arc;

    fn block_at(height: u32, time: Tai64, tx_ids: Vec<Bytes32>) -> CompressedBlock {
        let mut block = CompressedBlock::default();
        *block.header_mut() = BlockHeader::new_block(height.into(), time);
        *block.transactions_mut() = tx_ids;
        block
    }

    #[test]
    fn format_retention_duration__prefers_days() {
        assert_eq!(
            format_retention_duration(Duration::from_secs(30 * 86_400)),
            "30d"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(2 * 3_600)),
            "2h"
        );
        assert_eq!(format_retention_duration(Duration::from_secs(90)), "90s");
    }

    #[test]
    fn retention_window_error_message__names_retention() {
        let msg = retention_window_error_message(Duration::from_secs(30 * 86_400));
        assert!(msg.contains("history retention window"));
        assert!(msg.contains("30d"));
    }

    #[test]
    fn prune_before_height__finds_exclusive_bound() {
        let mut on_chain = Database::<OnChain>::in_memory();
        let t0 = Tai64::UNIX_EPOCH;
        let t_old = Tai64(t0.0.saturating_add(1));
        let t_keep = Tai64(t0.0.saturating_add(1_000));

        let tx_old = Bytes32::from([1; 32]);
        let tx_keep = Bytes32::from([2; 32]);

        on_chain
            .storage_as_mut::<FuelBlocks>()
            .insert(&0u32.into(), &block_at(0, t_old, vec![tx_old]))
            .unwrap();
        on_chain
            .storage_as_mut::<FuelBlocks>()
            .insert(&1u32.into(), &block_at(1, t_keep, vec![tx_keep]))
            .unwrap();

        // Cutoff between the two block times → prune height 0 only → prune_before = 1
        let cutoff = Tai64(t0.0.saturating_add(500));
        let before = prune_before_height(&on_chain, cutoff).unwrap();
        assert_eq!(before, Some(1u32.into()));
    }

    #[test]
    fn prune_history__scope_b_deletes_onchain_keeps_coins() {
        let mut on_chain = Database::<OnChain>::in_memory();
        let mut off_chain = Database::<OffChain>::in_memory();

        let t0 = Tai64::UNIX_EPOCH;
        let t_old = Tai64(t0.0.saturating_add(1));
        let t_keep = Tai64(t0.0.saturating_add(10_000));
        let tx_genesis = Bytes32::from([9; 32]);
        let tx_pruned = Bytes32::from([7; 32]);
        let tx_keep = Bytes32::from([8; 32]);

        let genesis_block = block_at(0, t_old, vec![tx_genesis]);
        let pruned_block = block_at(1, t_old, vec![tx_pruned]);
        let keep_block = block_at(2, t_keep, vec![tx_keep]);
        let pruned_id = pruned_block.id();
        let keep_id = keep_block.id();
        let utxo = UtxoId::new(tx_keep, 0);

        for (height, block, tx) in [
            (0u32, &genesis_block, tx_genesis),
            (1u32, &pruned_block, tx_pruned),
            (2u32, &keep_block, tx_keep),
        ] {
            let mut txn = on_chain.write_transaction();
            txn.storage_as_mut::<FuelBlocks>()
                .insert(&height.into(), block)
                .unwrap();
            txn.storage_as_mut::<Transactions>()
                .insert(&tx, &Default::default())
                .unwrap();
            if height == 2 {
                txn.storage_as_mut::<Coins>()
                    .insert(&utxo, &CompressedCoin::default())
                    .unwrap();
            }
            txn.commit().unwrap();
        }

        {
            let mut txn = off_chain.write_transaction();
            txn.storage_as_mut::<FuelBlockIdsToHeights>()
                .insert(&pruned_id, &1u32.into())
                .unwrap();
            txn.storage_as_mut::<TransactionStatuses>()
                .insert(
                    &tx_pruned,
                    &TransactionExecutionStatus::Success {
                        block_height: 1u32.into(),
                        time: t_old,
                        result: None,
                        receipts: Arc::new(vec![]),
                        total_gas: 0,
                        total_fee: 0,
                    },
                )
                .unwrap();
            txn.storage_as_mut::<OldFuelBlocks>()
                .insert(&1u32.into(), &pruned_block)
                .unwrap();
            txn.commit().unwrap();
        }
        {
            let mut txn = off_chain.write_transaction();
            txn.storage_as_mut::<FuelBlockIdsToHeights>()
                .insert(&keep_id, &2u32.into())
                .unwrap();
            txn.storage_as_mut::<TransactionStatuses>()
                .insert(
                    &tx_keep,
                    &TransactionExecutionStatus::Success {
                        block_height: 2u32.into(),
                        time: t_keep,
                        result: None,
                        receipts: Arc::new(vec![]),
                        total_gas: 0,
                        total_fee: 0,
                    },
                )
                .unwrap();
            txn.commit().unwrap();
        }

        let cutoff = Tai64(t0.0.saturating_add(500));
        let prune_before = resolve_prune_before(&on_chain, &off_chain, cutoff)
            .unwrap()
            .expect("expected heights to prune");
        assert_eq!(prune_before, 2u32.into());
        let report =
            prune_history(&mut on_chain, &mut off_chain, prune_before, cutoff).unwrap();

        assert!(report.deleted_transaction_statuses >= 1);
        assert_eq!(report.deleted_onchain_transactions, 1);
        assert_eq!(report.deleted_onchain_blocks, 0);

        assert!(
            on_chain
                .storage::<FuelBlocks>()
                .get(&0u32.into())
                .unwrap()
                .is_some()
        );
        assert!(
            on_chain
                .storage::<Transactions>()
                .get(&tx_genesis)
                .unwrap()
                .is_some()
        );
        assert!(
            on_chain
                .storage::<FuelBlocks>()
                .get(&1u32.into())
                .unwrap()
                .is_some()
        );
        assert_eq!(
            off_chain
                .storage::<FuelBlockIdsToHeights>()
                .get(&pruned_id)
                .unwrap()
                .as_deref(),
            Some(&1u32.into()),
            "boot-preserved header must keep id index after Old* sweep"
        );
        assert!(
            off_chain
                .storage::<OldFuelBlocks>()
                .get(&1u32.into())
                .unwrap()
                .is_none(),
            "OldFuelBlocks duplicate for boot-preserved height still pruned"
        );
        assert!(
            on_chain
                .storage::<Transactions>()
                .get(&tx_pruned)
                .unwrap()
                .is_none()
        );
        assert!(
            off_chain
                .storage::<TransactionStatuses>()
                .get(&tx_keep)
                .unwrap()
                .is_some()
        );
        assert!(
            on_chain
                .storage::<FuelBlocks>()
                .get(&2u32.into())
                .unwrap()
                .is_some()
        );
        assert!(
            on_chain
                .storage::<Transactions>()
                .get(&tx_keep)
                .unwrap()
                .is_some()
        );

        assert!(on_chain.storage::<Coins>().get(&utxo).unwrap().is_some());
    }

    #[test]
    fn prune_history__aggressive_retention_keeps_genesis_queryable() {
        let mut on_chain = Database::<OnChain>::in_memory();
        let mut off_chain = Database::<OffChain>::in_memory();

        let t0 = Tai64::UNIX_EPOCH;
        let t_old = Tai64(t0.0.saturating_add(1));
        let tx_genesis = Bytes32::from([1; 32]);
        let genesis_block = block_at(0, t_old, vec![tx_genesis]);

        {
            let mut txn = on_chain.write_transaction();
            txn.storage_as_mut::<FuelBlocks>()
                .insert(&0u32.into(), &genesis_block)
                .unwrap();
            txn.storage_as_mut::<Transactions>()
                .insert(&tx_genesis, &Default::default())
                .unwrap();
            txn.commit().unwrap();
        }

        let retention = Duration::from_secs(30 * 86_400);
        // cutoff == t_old would not age the only block (`time < cutoff`).
        let now = Tai64(t0.0.saturating_add(retention.as_secs() + 2));
        let cutoff = cutoff_time(now, retention);
        assert!(t_old < cutoff);
        let prune_before = resolve_prune_before(&on_chain, &off_chain, cutoff)
            .unwrap()
            .expect("genesis is older than 30d window");
        assert_eq!(prune_before, 1u32.into());

        prune_history(&mut on_chain, &mut off_chain, prune_before, cutoff).unwrap();

        assert!(
            on_chain
                .storage::<FuelBlocks>()
                .get(&0u32.into())
                .unwrap()
                .is_some(),
            "genesis FuelBlocks must survive aggressive retention prune"
        );
        assert!(
            on_chain
                .storage::<Transactions>()
                .get(&tx_genesis)
                .unwrap()
                .is_some(),
            "genesis txs must survive aggressive retention prune"
        );
    }

    #[test]
    fn prune_before_height__never_prunes_past_tip() {
        let mut on_chain = Database::<OnChain>::in_memory();
        let t0 = Tai64::UNIX_EPOCH;
        let t_old = Tai64(t0.0.saturating_add(1));

        let tx = Bytes32::from([3; 32]);
        let block = block_at(0, t_old, vec![tx]);
        on_chain
            .storage_as_mut::<FuelBlocks>()
            .insert(&0u32.into(), &block)
            .unwrap();

        let cutoff = Tai64(t0.0.saturating_add(10_000));
        let before = prune_before_height(&on_chain, cutoff).unwrap();
        assert_eq!(before, Some(0u32.into()));
        assert!(
            on_chain
                .storage::<FuelBlocks>()
                .get(&0u32.into())
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn prune_offchain_old_blocks_by_cutoff__pre_regenesis() {
        let mut on_chain = Database::<OnChain>::in_memory();
        let mut off_chain = Database::<OffChain>::in_memory();

        let t0 = Tai64::UNIX_EPOCH;
        let t_old = Tai64(t0.0.saturating_add(1));
        let t_keep = Tai64(t0.0.saturating_add(10_000));
        let tx_old = Bytes32::from([4; 32]);
        let old_block = block_at(5, t_old, vec![tx_old]);

        {
            let mut txn = on_chain.write_transaction();
            txn.storage_as_mut::<FuelBlocks>()
                .insert(
                    &100u32.into(),
                    &block_at(100, t_keep, vec![Bytes32::from([5; 32])]),
                )
                .unwrap();
            txn.commit().unwrap();
        }

        {
            let mut txn = off_chain.write_transaction();
            txn.storage_as_mut::<OldFuelBlocks>()
                .insert(&5u32.into(), &old_block)
                .unwrap();
            txn.storage_as_mut::<TransactionStatuses>()
                .insert(
                    &tx_old,
                    &TransactionExecutionStatus::Success {
                        block_height: 5u32.into(),
                        time: t_old,
                        result: None,
                        receipts: Arc::new(vec![]),
                        total_gas: 0,
                        total_fee: 0,
                    },
                )
                .unwrap();
            txn.commit().unwrap();
        }

        let cutoff = Tai64(t0.0.saturating_add(500));
        let prune_before = resolve_prune_before(&on_chain, &off_chain, cutoff)
            .unwrap()
            .expect("old offchain row should set bound");
        let report =
            prune_history(&mut on_chain, &mut off_chain, prune_before, cutoff).unwrap();

        assert!(report.deleted_old_blocks >= 1);
        assert!(
            off_chain
                .storage::<TransactionStatuses>()
                .get(&tx_old)
                .unwrap()
                .is_none()
        );
        assert!(
            on_chain
                .storage::<FuelBlocks>()
                .get(&100u32.into())
                .unwrap()
                .is_some()
        );
    }

    fn seed_three_blocks(
        on_chain: &mut Database<OnChain>,
    ) -> (Bytes32, Bytes32, Bytes32) {
        let t0 = Tai64::UNIX_EPOCH;
        let t_old = Tai64(t0.0.saturating_add(1));
        let t_keep = Tai64(t0.0.saturating_add(10_000));
        let tx_genesis = Bytes32::from([9; 32]);
        let tx_pruned = Bytes32::from([7; 32]);
        let tx_keep = Bytes32::from([8; 32]);

        for (height, time, tx) in [
            (0u32, t_old, tx_genesis),
            (1u32, t_old, tx_pruned),
            (2u32, t_keep, tx_keep),
        ] {
            let block = block_at(height, time, vec![tx]);
            let mut txn = on_chain.write_transaction();
            txn.storage_as_mut::<FuelBlocks>()
                .insert(&height.into(), &block)
                .unwrap();
            txn.storage_as_mut::<Transactions>()
                .insert(&tx, &Default::default())
                .unwrap();
            txn.commit().unwrap();
        }

        (tx_genesis, tx_pruned, tx_keep)
    }

    #[test]
    fn prune_history__stores_actual_cutoff_and_tx_markers() {
        let mut on_chain = Database::<OnChain>::in_memory();
        let mut off_chain = Database::<OffChain>::in_memory();
        let (tx_genesis, tx_pruned, tx_keep) = seed_three_blocks(&mut on_chain);

        let cutoff = Tai64(Tai64::UNIX_EPOCH.0.saturating_add(500));
        let prune_before = resolve_prune_before(&on_chain, &off_chain, cutoff)
            .unwrap()
            .expect("expected heights to prune");
        assert_eq!(prune_before, 2u32.into());

        let report =
            prune_history(&mut on_chain, &mut off_chain, prune_before, cutoff).unwrap();

        // Report value equals the persisted cutoff, which equals the first kept height.
        assert_eq!(report.prune_before, Some(2u32.into()));
        assert_eq!(stored_cutoff(&off_chain).unwrap(), Some(2u32.into()));

        // Below the cutoff: tx body removed, marker records its original height.
        assert!(
            on_chain
                .storage::<Transactions>()
                .get(&tx_pruned)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            off_chain
                .storage::<PrunedTransactions>()
                .get(&tx_pruned)
                .unwrap()
                .map(|height| *height),
            Some(1u32.into())
        );

        // The cutoff height itself and genesis are kept and are not marked pruned.
        assert!(
            on_chain
                .storage::<Transactions>()
                .get(&tx_keep)
                .unwrap()
                .is_some()
        );
        assert!(
            on_chain
                .storage::<Transactions>()
                .get(&tx_genesis)
                .unwrap()
                .is_some()
        );
        assert!(
            off_chain
                .storage::<PrunedTransactions>()
                .get(&tx_keep)
                .unwrap()
                .is_none()
        );
        assert!(
            off_chain
                .storage::<PrunedTransactions>()
                .get(&tx_genesis)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn prune_history__stored_cutoff_never_moves_backwards() {
        let mut on_chain = Database::<OnChain>::in_memory();
        let mut off_chain = Database::<OffChain>::in_memory();
        let _ = seed_three_blocks(&mut on_chain);

        let cutoff = Tai64(Tai64::UNIX_EPOCH.0.saturating_add(500));
        let first =
            prune_history(&mut on_chain, &mut off_chain, 2u32.into(), cutoff).unwrap();
        assert_eq!(first.prune_before, Some(2u32.into()));
        assert_eq!(stored_cutoff(&off_chain).unwrap(), Some(2u32.into()));

        // A later prune with a lower bound (e.g. wider retention) must not
        // report or persist a cutoff below the already pruned heights.
        let second =
            prune_history(&mut on_chain, &mut off_chain, 1u32.into(), cutoff).unwrap();
        assert_eq!(second.prune_before, Some(2u32.into()));
        assert_eq!(stored_cutoff(&off_chain).unwrap(), Some(2u32.into()));
    }
}
