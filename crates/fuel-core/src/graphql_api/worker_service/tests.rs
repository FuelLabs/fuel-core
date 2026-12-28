#![allow(non_snake_case)]

use super::*;
use crate::{
    database::{
        Database,
        database_description::off_chain::OffChain,
    },
    graphql_api::storage::relayed_transactions::RelayedTransactionStatuses,
    service::adapters::ready_signal::ReadySignal,
};
use fuel_core_services::{
    State,
    stream::IntoBoxStream,
};
use fuel_core_storage::StorageAsRef;
use fuel_core_types::{
    fuel_tx::Bytes32,
    fuel_types::BlockHeight,
    services::transaction_status::TransactionStatus,
};
use std::{
    sync::{
        Arc,
        Mutex,
        atomic::{
            AtomicBool,
            AtomicUsize,
            Ordering,
        },
    },
    time::Duration,
};

struct MockTxStatusManager;

impl ports::worker::TxStatusCompletion for MockTxStatusManager {
    fn send_complete(
        &self,
        _id: Bytes32,
        _block_height: &BlockHeight,
        _status: TransactionStatus,
    ) {
        // Do nothing
    }
}

#[tokio::test]
async fn run__relayed_transaction_events_are_added_to_storage() {
    let tx_id: Bytes32 = [1; 32].into();
    let block_height = 8.into();
    let failure = "blah blah blah".to_string();
    let database = Database::in_memory();
    let mut state_watcher = StateWatcher::started();

    // given
    let event = Event::ForcedTransactionFailed {
        id: tx_id.into(),
        block_height,
        failure: failure.clone(),
    };
    let block_importer = block_importer_for_event(event);

    // when
    let mut task =
        worker_task_with_block_importer_and_db(block_importer, database.clone());
    let _ = task.run(&mut state_watcher).await;
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    // then
    let expected = RelayedTransactionStatus::Failed {
        block_height,
        failure,
    };
    let storage = database.storage_as_ref::<RelayedTransactionStatuses>();
    let actual = storage.get(&tx_id).unwrap().unwrap();
    assert_eq!(*actual, expected);
}

fn block_importer_for_event(event: Event) -> BoxStream<SharedImportResult> {
    let block = Arc::new(
        ImportResult {
            sealed_block: Default::default(),
            tx_status: vec![],
            events: vec![event],
            source: Default::default(),
        }
        .wrap(),
    );
    let blocks: Vec<SharedImportResult> = vec![block];
    tokio_stream::iter(blocks).into_boxed()
}

fn worker_task_with_block_importer_and_db<D: ports::worker::OffChainDatabase>(
    block_importer: BoxStream<SharedImportResult>,
    database: D,
) -> Task<MockTxStatusManager, D> {
    let tx_status_manager = MockTxStatusManager;
    let chain_id = Default::default();
    Task {
        tx_status_manager,
        block_importer,
        database,
        chain_id,
        continue_on_error: false,
        balances_indexation_enabled: true,
        coins_to_spend_indexation_enabled: true,
        asset_metadata_indexation_enabled: true,
        base_asset_id: Default::default(),
        shared_state: SharedState {
            fee_asset_rates: Default::default(),
            block_height_subscription_handler: Default::default(),
            block_subscription: tokio::sync::broadcast::channel(1).0,
        },
        startup_sync: None,
        off_chain_indexer_ready: ReadySignal::new(),
    }
}

struct FixedHeight(Option<BlockHeight>);

impl ports::worker::OnChainDatabase for FixedHeight {
    fn latest_height(&self) -> StorageResult<Option<BlockHeight>> {
        Ok(self.0)
    }
}

struct CountingImporter {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl ports::worker::BlockImporter for CountingImporter {
    fn block_events(&self) -> BoxStream<SharedImportResult> {
        futures::stream::pending().into_boxed()
    }

    fn block_event_at_height(
        &self,
        height: BlockAt,
    ) -> anyhow::Result<SharedImportResult> {
        assert!(
            matches!(height, BlockAt::Genesis),
            "expected the genesis gap, got {height:?}"
        );
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Arc::new(
            ImportResult {
                sealed_block: Default::default(),
                tx_status: vec![],
                events: vec![],
                source: Default::default(),
            }
            .wrap(),
        ))
    }
}

#[tokio::test]
async fn into_task_returns_before_off_chain_catch_up() {
    use crate::database::database_description::off_chain::OffChain;

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let database = Database::<OffChain>::in_memory();
    let init = InitializeTask {
        chain_id: Default::default(),
        continue_on_error: false,
        tx_status_manager: MockTxStatusManager,
        blocks_events: futures::stream::pending().into_boxed(),
        block_importer: CountingImporter {
            calls: calls.clone(),
        },
        on_chain_database: FixedHeight(Some(BlockHeight::new(0))),
        off_chain_database: database.clone(),
        base_asset_id: Default::default(),
        shared_state: SharedState {
            fee_asset_rates: Default::default(),
            block_height_subscription_handler: Default::default(),
            block_subscription: tokio::sync::broadcast::channel(1).0,
        },
        parallel_blocks: NonZeroUsize::MIN,
        off_chain_indexer_ready: ReadySignal::new(),
    };

    let mut task = init
        .into_task(&StateWatcher::started(), ())
        .await
        .expect("into_task");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "catch-up must not run inside into_task"
    );

    let mut watcher = StateWatcher::started();
    let pending =
        tokio::time::timeout(std::time::Duration::from_secs(2), task.run(&mut watcher))
            .await;
    assert!(
        pending.is_err(),
        "catch-up should finish and the live loop should stay pending, got {pending:?}"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        ports::worker::OffChainDatabase::latest_height(&database).unwrap(),
        Some(BlockHeight::new(0))
    );
}

fn shared_import_at(height: u32) -> SharedImportResult {
    use fuel_core_types::blockchain::{
        SealedBlock,
        block::Block,
    };

    let mut block = Block::default();
    block
        .header_mut()
        .set_block_height(BlockHeight::new(height));
    Arc::new(
        ImportResult {
            sealed_block: SealedBlock {
                entity: block,
                consensus: Default::default(),
            },
            tx_status: vec![],
            events: vec![],
            source: Default::default(),
        }
        .wrap(),
    )
}

#[tokio::test]
async fn catch_up_applies_live_successor_without_revalidation() {
    use crate::database::database_description::off_chain::OffChain;
    use futures::StreamExt;

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let database = Database::<OffChain>::in_memory();
    // Genesis is not in the live stream. Height 1 was committed during catch-up
    // and must be applied from the stream, not re-validated.
    let blocks_events = futures::stream::iter(vec![shared_import_at(1)])
        .chain(futures::stream::pending())
        .into_boxed();
    let init = InitializeTask {
        chain_id: Default::default(),
        continue_on_error: false,
        tx_status_manager: MockTxStatusManager,
        blocks_events,
        block_importer: CountingImporter {
            calls: calls.clone(),
        },
        on_chain_database: FixedHeight(Some(BlockHeight::new(1))),
        off_chain_database: database.clone(),
        base_asset_id: Default::default(),
        shared_state: SharedState {
            fee_asset_rates: Default::default(),
            block_height_subscription_handler: Default::default(),
            block_subscription: tokio::sync::broadcast::channel(1).0,
        },
        parallel_blocks: NonZeroUsize::MIN,
        off_chain_indexer_ready: ReadySignal::new(),
    };

    let mut task = init
        .into_task(&StateWatcher::started(), ())
        .await
        .expect("into_task");
    let mut watcher = StateWatcher::started();
    let pending =
        tokio::time::timeout(std::time::Duration::from_secs(2), task.run(&mut watcher))
            .await;
    assert!(
        pending.is_err(),
        "catch-up should finish and the live loop should stay pending, got {pending:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "only the historical genesis gap is re-validated"
    );
    assert_eq!(
        ports::worker::OffChainDatabase::latest_height(&database).unwrap(),
        Some(BlockHeight::new(1))
    );
}

#[tokio::test]
async fn catch_up_accepts_live_block_ahead_of_stale_on_chain_height() {
    use crate::database::database_description::off_chain::OffChain;
    use futures::StreamExt;

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let database = Database::<OffChain>::in_memory();
    // Height 1 is already committed on the stream. `latest_height` still
    // reports the previous tip. Catch-up must apply the live block, not
    // shut down with a rewind error.
    let blocks_events = futures::stream::iter(vec![shared_import_at(1)])
        .chain(futures::stream::pending())
        .into_boxed();
    let init = InitializeTask {
        chain_id: Default::default(),
        continue_on_error: false,
        tx_status_manager: MockTxStatusManager,
        blocks_events,
        block_importer: CountingImporter {
            calls: calls.clone(),
        },
        on_chain_database: FixedHeight(Some(BlockHeight::new(0))),
        off_chain_database: database.clone(),
        base_asset_id: Default::default(),
        shared_state: SharedState {
            fee_asset_rates: Default::default(),
            block_height_subscription_handler: Default::default(),
            block_subscription: tokio::sync::broadcast::channel(1).0,
        },
        parallel_blocks: NonZeroUsize::MIN,
        off_chain_indexer_ready: ReadySignal::new(),
    };

    let mut task = init
        .into_task(&StateWatcher::started(), ())
        .await
        .expect("into_task");
    let mut watcher = StateWatcher::started();
    let pending =
        tokio::time::timeout(std::time::Duration::from_secs(2), task.run(&mut watcher))
            .await;
    assert!(
        pending.is_err(),
        "catch-up should finish and the live loop should stay pending, got {pending:?}"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        ports::worker::OffChainDatabase::latest_height(&database).unwrap(),
        Some(BlockHeight::new(1))
    );
}

struct SlowGenesisImporter {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl ports::worker::BlockImporter for SlowGenesisImporter {
    fn block_events(&self) -> BoxStream<SharedImportResult> {
        futures::stream::pending().into_boxed()
    }

    fn block_event_at_height(
        &self,
        height: BlockAt,
    ) -> anyhow::Result<SharedImportResult> {
        assert!(
            matches!(height, BlockAt::Genesis),
            "expected the genesis gap, got {height:?}"
        );
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(50));
        Ok(shared_import_at(0))
    }
}

#[tokio::test]
async fn catch_up_applies_live_blocks_without_revalidating_dropped_stream_events() {
    use crate::database::database_description::off_chain::OffChain;

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let database = Database::<OffChain>::in_memory();
    use futures::StreamExt;
    let live_blocks: Vec<_> = (1..=300).map(shared_import_at).collect();
    let blocks_events = tokio_stream::iter(live_blocks)
        .chain(futures::stream::pending())
        .into_boxed();
    let ready_signal = ReadySignal::new();
    let init = InitializeTask {
        chain_id: Default::default(),
        continue_on_error: false,
        tx_status_manager: MockTxStatusManager,
        blocks_events,
        block_importer: SlowGenesisImporter {
            calls: calls.clone(),
        },
        on_chain_database: FixedHeight(Some(BlockHeight::new(300))),
        off_chain_database: database.clone(),
        base_asset_id: Default::default(),
        shared_state: SharedState {
            fee_asset_rates: Default::default(),
            block_height_subscription_handler: Default::default(),
            block_subscription: tokio::sync::broadcast::channel(1).0,
        },
        parallel_blocks: NonZeroUsize::MIN,
        off_chain_indexer_ready: ready_signal.clone(),
    };

    let mut task = init
        .into_task(&StateWatcher::started(), ())
        .await
        .expect("into_task");
    let mut watcher = StateWatcher::started();
    let pending =
        tokio::time::timeout(std::time::Duration::from_secs(30), task.run(&mut watcher))
            .await;
    assert!(
        pending.is_err(),
        "catch-up should finish and the live loop should stay pending, got {pending:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "live blocks during slow genesis re-validation must not be dropped and re-read"
    );
    assert_eq!(
        ports::worker::OffChainDatabase::latest_height(&database).unwrap(),
        Some(BlockHeight::new(300))
    );
    assert!(ready_signal.is_ready());
}

/// Re-validates any block. `work` runs for each height and can fail it.
struct SlowImporter {
    work: Box<dyn Fn(u32) -> anyhow::Result<()> + Send + Sync>,
    running: Arc<AtomicUsize>,
    max_running: Arc<AtomicUsize>,
    revalidated: Arc<Mutex<Vec<u32>>>,
}

impl SlowImporter {
    fn new(work: impl Fn(u32) -> anyhow::Result<()> + Send + Sync + 'static) -> Self {
        Self {
            work: Box::new(work),
            running: Default::default(),
            max_running: Default::default(),
            revalidated: Default::default(),
        }
    }
}

impl ports::worker::BlockImporter for SlowImporter {
    fn block_events(&self) -> BoxStream<SharedImportResult> {
        futures::stream::pending().into_boxed()
    }

    fn block_event_at_height(
        &self,
        height: BlockAt,
    ) -> anyhow::Result<SharedImportResult> {
        let height = match height {
            BlockAt::Genesis => 0,
            BlockAt::Specific(height) => height.into(),
        };
        self.revalidated.lock().unwrap().push(height);
        let running = self
            .running
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.max_running.fetch_max(running, Ordering::SeqCst);
        let result = (self.work)(height);
        self.running.fetch_sub(1, Ordering::SeqCst);
        result.map(|_| shared_import_at(height))
    }
}

fn sleep_ms(ms: u64) -> anyhow::Result<()> {
    std::thread::sleep(Duration::from_millis(ms));
    Ok(())
}

/// Gives up after 10 seconds so that a broken test fails instead of hanging.
fn block_until(condition: impl Fn() -> bool) {
    let started = Instant::now();
    while !condition() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(1));
    }
}

const PARALLEL_BLOCKS: NonZeroUsize = NonZeroUsize::new(8).unwrap();

async fn catch_up_task(
    importer: SlowImporter,
    live_blocks: BoxStream<SharedImportResult>,
    on_chain_height: u32,
    database: &Database<OffChain>,
) -> Task<MockTxStatusManager, Database<OffChain>> {
    InitializeTask {
        chain_id: Default::default(),
        continue_on_error: false,
        tx_status_manager: MockTxStatusManager,
        blocks_events: live_blocks,
        block_importer: importer,
        on_chain_database: FixedHeight(Some(on_chain_height.into())),
        off_chain_database: database.clone(),
        base_asset_id: Default::default(),
        shared_state: SharedState {
            block_height_subscription_handler: Default::default(),
            block_subscription: tokio::sync::broadcast::channel(1).0,
            fee_asset_rates: Default::default(),
        },
        parallel_blocks: PARALLEL_BLOCKS,
        off_chain_indexer_ready: ReadySignal::new(),
    }
    .into_task(&StateWatcher::started(), ())
    .await
    .expect("into_task")
}

fn off_chain_height(database: &Database<OffChain>) -> Option<u32> {
    ports::worker::OffChainDatabase::latest_height(database)
        .unwrap()
        .map(Into::into)
}

#[tokio::test]
async fn catch_up_revalidates_missing_blocks_in_parallel() {
    // Given
    let started = Arc::new(AtomicUsize::new(0));
    let importer = SlowImporter::new({
        let started = started.clone();
        move |height| {
            // Blocks 1 to 8 only finish once all of them are running.
            if height > 0 {
                started.fetch_add(1, Ordering::SeqCst);
                block_until(|| started.load(Ordering::SeqCst) >= PARALLEL_BLOCKS.get());
            }
            sleep_ms(5)
        }
    });
    let max_running = importer.max_running.clone();
    let database = Database::<OffChain>::in_memory();
    let no_live_blocks = futures::stream::pending().into_boxed();
    let mut task = catch_up_task(importer, no_live_blocks, 30, &database).await;

    // When
    let caught_up = task.finish_startup_sync(&mut StateWatcher::started()).await;

    // Then
    assert!(caught_up.unwrap());
    assert_eq!(off_chain_height(&database), Some(30));
    assert_eq!(max_running.load(Ordering::SeqCst), PARALLEL_BLOCKS.get());
}

#[tokio::test]
async fn catch_up_revalidates_one_block_at_a_time_when_parallel_blocks_is_one() {
    // Given
    let importer = SlowImporter::new(|_| sleep_ms(5));
    let max_running = importer.max_running.clone();
    let database = Database::<OffChain>::in_memory();
    let no_live_blocks = futures::stream::pending().into_boxed();
    let mut task = catch_up_task(importer, no_live_blocks, 10, &database).await;
    task.startup_sync.as_mut().unwrap().parallel_blocks = NonZeroUsize::MIN;

    // When
    let caught_up = task.finish_startup_sync(&mut StateWatcher::started()).await;

    // Then
    assert!(caught_up.unwrap());
    assert_eq!(off_chain_height(&database), Some(10));
    assert_eq!(max_running.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn catch_up_indexes_blocks_in_order_when_later_ones_finish_first() {
    // Given
    let importer =
        SlowImporter::new(|height| sleep_ms(if height % 4 == 1 { 30 } else { 0 }));
    let database = Database::<OffChain>::in_memory();
    let no_live_blocks = futures::stream::pending().into_boxed();
    let mut task = catch_up_task(importer, no_live_blocks, 30, &database).await;

    // When
    let caught_up = task.finish_startup_sync(&mut StateWatcher::started()).await;

    // Then
    // The database rejects a block that is not the next height.
    assert!(caught_up.unwrap());
    assert_eq!(off_chain_height(&database), Some(30));
}

#[tokio::test]
async fn catch_up_indexes_nothing_after_an_invalid_block() {
    // Given
    let importer = SlowImporter::new(|height| {
        anyhow::ensure!(height != 5, "invalid block");
        sleep_ms(if height > 5 { 50 } else { 0 })
    });
    let running = importer.running.clone();
    let database = Database::<OffChain>::in_memory();
    let no_live_blocks = futures::stream::pending().into_boxed();
    let mut task = catch_up_task(importer, no_live_blocks, 30, &database).await;

    // When
    let caught_up = task.finish_startup_sync(&mut StateWatcher::started()).await;

    // Then
    assert!(caught_up.is_err());
    assert_eq!(off_chain_height(&database), Some(4));
    assert_eq!(running.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn catch_up_waits_for_running_revalidations_before_stopping() {
    // Given
    let started = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    let importer = SlowImporter::new({
        let (started, release) = (started.clone(), release.clone());
        move |height| {
            if height > 0 {
                started.fetch_add(1, Ordering::SeqCst);
                block_until(|| release.load(Ordering::SeqCst));
            }
            Ok(())
        }
    });
    let running = importer.running.clone();
    let database = Database::<OffChain>::in_memory();
    let no_live_blocks = futures::stream::pending().into_boxed();
    let mut task = catch_up_task(importer, no_live_blocks, 30, &database).await;
    let (state, watcher) = tokio::sync::watch::channel(State::Started);
    let catch_up = tokio::spawn(async move {
        let mut watcher = watcher.into();
        task.finish_startup_sync(&mut watcher).await
    });
    block_until(|| started.load(Ordering::SeqCst) == PARALLEL_BLOCKS.get());

    // When
    state.send(State::Stopping).unwrap();

    // Then
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!catch_up.is_finished());
    assert_eq!(running.load(Ordering::SeqCst), PARALLEL_BLOCKS.get());
    release.store(true, Ordering::SeqCst);
    assert!(!catch_up.await.unwrap().unwrap());
    assert_eq!(running.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn catch_up_uses_a_live_block_that_is_also_being_revalidated() {
    // Given
    // Block 3 reaches the live stream while catch-up is re-validating it, and
    // that re-validation then fails. Block 4 is not in the live stream yet.
    let revalidating = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let importer = SlowImporter::new({
        let (revalidating, release) = (revalidating.clone(), release.clone());
        move |height| {
            if height == 3 {
                revalidating.store(true, Ordering::SeqCst);
                block_until(|| release.load(Ordering::SeqCst));
                anyhow::bail!("the live block should be used instead");
            }
            Ok(())
        }
    });
    let revalidated = importer.revalidated.clone();
    let live_blocks = futures::stream::once(async move {
        while !revalidating.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        release.store(true, Ordering::SeqCst);
        shared_import_at(3)
    })
    .chain(futures::stream::pending())
    .into_boxed();
    let database = Database::<OffChain>::in_memory();
    let mut task = catch_up_task(importer, live_blocks, 4, &database).await;

    // When
    let caught_up = task.finish_startup_sync(&mut StateWatcher::started()).await;

    // Then
    assert!(caught_up.unwrap());
    assert_eq!(off_chain_height(&database), Some(4));
    let mut revalidated = revalidated.lock().unwrap().clone();
    revalidated.sort();
    assert_eq!(revalidated, vec![0, 1, 2, 3, 4]);
}

#[tokio::test]
async fn catch_up_does_not_revalidate_a_block_from_the_live_stream() {
    // Given
    let importer = SlowImporter::new(|_| Ok(()));
    let revalidated = importer.revalidated.clone();
    let live_blocks = futures::stream::iter([shared_import_at(4)])
        .chain(futures::stream::pending())
        .into_boxed();
    let database = Database::<OffChain>::in_memory();
    let mut task = catch_up_task(importer, live_blocks, 4, &database).await;

    // When
    let caught_up = task.finish_startup_sync(&mut StateWatcher::started()).await;

    // Then
    assert!(caught_up.unwrap());
    assert_eq!(off_chain_height(&database), Some(4));
    let mut revalidated = revalidated.lock().unwrap().clone();
    revalidated.sort();
    assert_eq!(revalidated, vec![0, 1, 2, 3]);
}
