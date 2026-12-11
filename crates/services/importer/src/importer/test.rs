#![allow(non_snake_case)]

use crate::{
    Importer,
    importer::Error,
    ports::{
        ImporterDatabase,
        MockBlockVerifier,
        MockDatabaseTransaction,
        MockValidator,
        Transactional,
    },
};
use anyhow::anyhow;
use fuel_core_storage::{
    Error as StorageError,
    MerkleRoot,
    Result as StorageResult,
    transactional::{
        Changes,
        StorageChanges,
    },
};
use fuel_core_types::{
    blockchain::{
        SealedBlock,
        block::Block,
        consensus::Consensus,
    },
    fuel_types::BlockHeight,
    services::{
        Uncommitted,
        block_importer::{
            ImportResult,
            UncommittedResult,
        },
        executor::{
            Error as ExecutorError,
            Result as ExecutorResult,
            UncommittedValidationResult,
            ValidationResult,
        },
    },
};
use test_case::test_case;
use tokio::sync::{
    TryAcquireError,
    broadcast::error::TryRecvError,
};

#[test]
fn block_fee_metric_counts_burned_fees_in_base_units() {
    use fuel_core_types::fuel_tx::{
        Output,
        Transaction,
        TransactionBuilder,
    };

    let fuel = [1; 32].into();
    let script = TransactionBuilder::script(vec![], vec![])
        .add_output(Output::change(Default::default(), 0, fuel))
        .fee_asset(0)
        .finalize_as_transaction();
    let mint = |asset, price| {
        Transaction::mint(
            Default::default(),
            Default::default(),
            Default::default(),
            0,
            asset,
            price,
        )
        .into()
    };
    let transactions = [
        Transaction::Script(Default::default()),
        script,
        mint(fuel, 5),
        mint(Default::default(), 2),
    ];
    assert_eq!(
        super::block_fee_in_base_units(&transactions, [7, 13, 0, 0].into_iter()),
        7 + 5
    );
}

mockall::mock! {
    pub Database {}

    impl Transactional for Database {
        type Transaction<'a> = MockDatabaseTransaction
        where
            Self: 'a;

        fn storage_transaction(&self, changes: Changes) -> MockDatabaseTransaction;
    }

    impl ImporterDatabase for Database {
        fn latest_block_height(&self) -> StorageResult<Option<BlockHeight>>;

        fn latest_block_root(&self) -> StorageResult<Option<MerkleRoot>>;

        fn commit_changes(
            &mut self,
            changes: StorageChanges,
        ) -> StorageResult<()>;
    }
}

fn u32_to_merkle_root(number: u32) -> MerkleRoot {
    let mut root = [0; 32];
    root[0..4].copy_from_slice(&number.to_be_bytes());
    MerkleRoot::from(root)
}

fn genesis(height: u32) -> SealedBlock {
    let mut block = Block::default();
    block.header_mut().set_block_height(height.into());
    block.header_mut().recalculate_metadata();

    SealedBlock {
        entity: block,
        consensus: Consensus::Genesis(Default::default()),
    }
}

fn poa_block(height: u32) -> SealedBlock {
    let mut block = Block::default();
    block.header_mut().set_block_height(height.into());
    block.header_mut().recalculate_metadata();

    SealedBlock {
        entity: block,
        consensus: Consensus::PoA(Default::default()),
    }
}

fn underlying_db<R>(result: R, commits: usize) -> impl Fn() -> MockDatabase
where
    R: Fn() -> StorageResult<Option<u32>> + Send + Clone + 'static,
{
    move || {
        let result_height = result.clone();
        let result_root = result.clone();
        let mut db = MockDatabase::default();
        db.expect_latest_block_height()
            .returning(move || result_height().map(|v| v.map(Into::into)));
        db.expect_latest_block_root()
            .returning(move || result_root().map(|v| v.map(u32_to_merkle_root)));
        db.expect_commit_changes()
            .times(commits)
            .returning(|_| Ok(()));
        db
    }
}

fn db_transaction<H, B>(
    height: H,
    store_block: B,
) -> impl Fn() -> MockDatabaseTransaction + Sync + Send + 'static + Clone
where
    H: Fn() -> StorageResult<Option<u32>> + Sync + Send + 'static + Clone,
    B: Fn() -> StorageResult<bool> + Sync + Send + 'static + Clone,
{
    move || {
        let height = height.clone();
        let store_block = store_block.clone();
        let mut db = MockDatabaseTransaction::default();
        db.expect_latest_block_root()
            .returning(move || height().map(|v| v.map(u32_to_merkle_root)));
        db.expect_store_new_block()
            .returning(move |_, _| store_block());
        db.expect_into_changes().returning(Changes::default);
        db
    }
}

fn ok<T: Clone, Err>(entity: T) -> impl Fn() -> Result<T, Err> + Clone {
    move || Ok(entity.clone())
}

fn storage_failure<T>() -> StorageResult<T> {
    Err(StorageError::Other(anyhow!("Some failure")))
}

fn storage_failure_error() -> Error {
    storage_failure::<()>().unwrap_err().into()
}

fn ex_result() -> ExecutorResult<UncommittedValidationResult<Changes>> {
    Ok(Uncommitted::new(
        ValidationResult {
            tx_status: vec![],
            events: vec![],
        },
        Default::default(),
    ))
}

fn execution_failure<T>() -> ExecutorResult<T> {
    Err(ExecutorError::BlockMismatch)
}

fn execution_failure_error() -> Error {
    Error::FailedExecution(ExecutorError::BlockMismatch)
}

fn executor<R>(result: R) -> MockValidator
where
    R: Fn() -> ExecutorResult<UncommittedValidationResult<Changes>> + Send + 'static,
{
    let mut executor = MockValidator::default();
    executor.expect_validate().return_once(move |_| result());

    executor
}

fn verification_failure<T>() -> anyhow::Result<T> {
    Err(anyhow!("Not verified"))
}

fn verification_failure_error() -> Error {
    Error::FailedVerification(verification_failure::<()>().unwrap_err())
}

fn verifier<R>(result: R) -> MockBlockVerifier
where
    R: Fn() -> anyhow::Result<()> + Send + 'static,
{
    let mut verifier = MockBlockVerifier::default();
    verifier
        .expect_verify_block_fields()
        .return_once(move |_, _| result());

    verifier
}

//////////////// SealedBlock, UnderlyingDB, ExecutionDB ///////////////
//////////////// //////////// Genesis Block /////////// ////////////////
#[test_case(
    genesis(0),
    underlying_db(ok(None), 1),
    db_transaction(ok(None), ok(true))
    => Ok(());
    "successfully imports genesis block when latest block not found"
)]
#[test_case(
    genesis(113),
    underlying_db(ok(None), 1),
    db_transaction(ok(None), ok(true))
    => Ok(());
    "successfully imports block at arbitrary height when executor db expects it and last block not found"
)]
#[test_case(
    genesis(0),
    underlying_db(storage_failure, 0),
    db_transaction(ok(Some(0)), ok(true))
    => Err(storage_failure_error());
    "fails to import genesis when underlying database fails"
)]
#[test_case(
    genesis(0),
    underlying_db(ok(Some(0)), 0),
    db_transaction(ok(Some(0)), ok(true))
    => Err(Error::InvalidUnderlyingDatabaseGenesisState);
    "fails to import genesis block when already exists"
)]
#[test_case(
    genesis(1),
    underlying_db(ok(None), 0),
    db_transaction(ok(Some(0)), ok(true))
    => Err(Error::InvalidDatabaseStateAfterExecution(None, Some(u32_to_merkle_root(0))));
    "fails to import genesis block when next height is not 0"
)]
#[test_case(
    genesis(0),
    underlying_db(ok(None), 0),
    db_transaction(ok(None), ok(false))
    => Err(Error::NotUnique(0u32.into()));
    "fails to import genesis block when block exists for height 0"
)]
#[tokio::test]
async fn commit_result_genesis(
    sealed_block: SealedBlock,
    underlying_db: impl Fn() -> MockDatabase,
    db_transaction: impl Fn() -> MockDatabaseTransaction + Sync + Send + 'static,
) -> Result<(), Error> {
    commit_result_assert(sealed_block, underlying_db(), db_transaction).await
}

//////////////////////////// PoA Block ////////////////////////////
#[test_case(
    poa_block(1),
    underlying_db(ok(Some(0)), 1),
    db_transaction(ok(Some(0)), ok(true))
    => Ok(());
    "successfully imports block at height 1 when latest block is genesis"
)]
#[test_case(
    poa_block(113),
    underlying_db(ok(Some(112)), 1),
    db_transaction(ok(Some(112)), ok(true))
    => Ok(());
    "successfully imports block at arbitrary height when latest block height is one fewer and executor db expects it"
)]
#[test_case(
    poa_block(0),
    underlying_db(ok(Some(0)), 0),
    db_transaction(ok(Some(1)), ok(true))
    => Err(Error::ZeroNonGenericHeight);
    "fails to import PoA block with height 0"
)]
#[test_case(
    poa_block(113),
    underlying_db(ok(Some(111)), 0),
    db_transaction(ok(Some(113)), ok(true))
    => Err(Error::IncorrectBlockHeight(112u32.into(), 113u32.into()));
    "fails to import block at height 113 when latest block height is 111"
)]
#[test_case(
    poa_block(113),
    underlying_db(ok(Some(114)), 0),
    db_transaction(ok(Some(113)), ok(true))
    => Err(Error::IncorrectBlockHeight(115u32.into(), 113u32.into()));
    "fails to import block at height 113 when latest block height is 114"
)]
#[test_case(
    poa_block(113),
    underlying_db(ok(Some(112)), 0),
    db_transaction(ok(Some(114)), ok(true))
    => Err(Error::InvalidDatabaseStateAfterExecution(Some(u32_to_merkle_root(112u32)), Some(u32_to_merkle_root(114u32))));
    "fails to import block 113 when executor db expects height 114"
)]
#[test_case(
    poa_block(113),
    underlying_db(ok(Some(112)), 0),
    db_transaction(storage_failure, ok(true))
    => Err(storage_failure_error());
    "fails to import block when executor db fails to find latest block"
)]
#[test_case(
    poa_block(113),
    underlying_db(ok(Some(112)), 0),
    db_transaction(ok(Some(112)), ok(false))
    => Err(Error::NotUnique(113u32.into()));
    "fails to import block when block exists"
)]
#[test_case(
    poa_block(113),
    underlying_db(ok(Some(112)), 0),
    db_transaction(ok(Some(112)), storage_failure)
    => Err(storage_failure_error());
    "fails to import block when executor db fails to find block"
)]
#[tokio::test]
async fn commit_result_and_execute_and_commit_poa<DbTransaction>(
    sealed_block: SealedBlock,
    underlying_db: impl Fn() -> MockDatabase,
    db_transaction: DbTransaction,
) -> Result<(), Error>
where
    DbTransaction: Sync + Send + 'static,
    DbTransaction: Fn() -> MockDatabaseTransaction,
    DbTransaction: Clone,
{
    // `execute_and_commit` and `commit_result` should have the same
    // validation rules(-> test cases) during committing the result.
    let db_transaction_1 = db_transaction.clone();
    let commit_result =
        commit_result_assert(sealed_block.clone(), underlying_db(), db_transaction_1)
            .await;
    let mut db = underlying_db();
    db.expect_storage_transaction()
        .returning(move |_| db_transaction());
    let execute_and_commit_result = execute_and_commit_assert(
        sealed_block,
        db,
        executor(ex_result),
        verifier(ok(())),
    )
    .await;
    assert_eq!(commit_result, execute_and_commit_result);
    commit_result
}

async fn commit_result_assert(
    sealed_block: SealedBlock,
    mut underlying_db: MockDatabase,
    db_transaction: impl Fn() -> MockDatabaseTransaction + Sync + Send + 'static,
) -> Result<(), Error> {
    underlying_db
        .expect_storage_transaction()
        .returning(move |_| db_transaction());
    let expected_to_broadcast = sealed_block.clone();
    let importer =
        Importer::default_config(underlying_db, executor(ex_result), verifier(ok(())));
    let uncommitted_result = UncommittedResult::new(
        ImportResult::new_from_local(sealed_block, vec![], vec![]),
        Default::default(),
    );

    let mut imported_blocks = importer.subscribe();
    let result = importer.commit_result(uncommitted_result).await;

    if result.is_ok() {
        let actual_sealed_block = imported_blocks.try_recv().unwrap();
        assert_eq!(actual_sealed_block.sealed_block, expected_to_broadcast);
        match imported_blocks.try_recv() {
            Err(err) => {
                assert_eq!(err, TryRecvError::Empty);
            }
            _ => {
                panic!("We should broadcast only one block");
            }
        }
    }

    result
}

async fn execute_and_commit_assert(
    sealed_block: SealedBlock,
    underlying_db: MockDatabase,
    executor: MockValidator,
    verifier: MockBlockVerifier,
) -> Result<(), Error> {
    let expected_to_broadcast = sealed_block.clone();
    let (committed, observed) = std::sync::mpsc::channel();
    let importer = Importer::new_with_observer(
        Default::default(),
        Default::default(),
        underlying_db,
        executor,
        verifier,
        move |block| committed.send(block.id()).unwrap(),
    );

    let mut imported_blocks = importer.subscribe();
    let result = importer.execute_and_commit(sealed_block).await;
    assert_eq!(
        observed.try_recv().ok(),
        result.is_ok().then(|| expected_to_broadcast.entity.id())
    );

    if result.is_ok() {
        let actual_sealed_block = imported_blocks.try_recv().unwrap();
        assert_eq!(actual_sealed_block.sealed_block, expected_to_broadcast);

        match imported_blocks.try_recv() {
            Err(err) => {
                assert_eq!(err, TryRecvError::Empty);
            }
            _ => {
                panic!("We should broadcast only one block");
            }
        }
    }

    result
}

#[tokio::test]
async fn commit_result_fail_when_locked() {
    let importer = Importer::default_config(
        MockDatabase::default(),
        executor(ex_result),
        verifier(ok(())),
    );
    let uncommitted_result =
        UncommittedResult::new(ImportResult::default(), Default::default());

    let _guard = importer.lock();
    assert_eq!(
        importer.commit_result(uncommitted_result).await,
        Err(Error::Semaphore(TryAcquireError::NoPermits))
    );
}

#[tokio::test]
async fn execute_and_commit_fail_when_locked() {
    let importer = Importer::default_config(
        MockDatabase::default(),
        MockValidator::default(),
        MockBlockVerifier::default(),
    );

    let _guard = importer.lock();
    assert_eq!(
        importer.execute_and_commit(Default::default()).await,
        Err(Error::Semaphore(TryAcquireError::NoPermits))
    );
}

#[test]
fn one_lock_at_the_same_time() {
    let importer = Importer::default_config(
        MockDatabase::default(),
        MockValidator::default(),
        MockBlockVerifier::default(),
    );

    let _guard = importer.lock();
    assert_eq!(
        importer.lock().map(|_| ()),
        Err(Error::Semaphore(TryAcquireError::NoPermits))
    );
}

/// Contract for PoA's `is_importer_guard_contended` (DEVOPS-1764 / #3349).
///
/// `Error` converts to `anyhow` via `Error::msg`, so PoA matches Display
/// substrings. Pin those fragments here so a Display rewrite fails CI
/// instead of silently dropping the contended-importer debug signal.
#[test]
fn semaphore_no_permits_display_keeps_poa_contention_markers() {
    let err = Error::Semaphore(TryAcquireError::NoPermits);
    let as_anyhow = anyhow::Error::from(err);
    let msg = as_anyhow.to_string();
    assert!(
        msg.contains("commit is already in the progress"),
        "missing importer-guard Display prefix; got {msg:?}"
    );
    assert!(
        msg.contains("no permits"),
        "missing TryAcquireError::NoPermits Display fragment; got {msg:?}"
    );
}

///////// New block, Block After Execution, Verification result, commits /////////
#[test_case(
    genesis(113), ex_result, ok(()), 0
    => Err(Error::ExecuteGenesis);
    "cannot execute genesis block"
)]
#[test_case(
    poa_block(1), ex_result, ok(()), 1
    => Ok(());
    "commits block 1"
)]
#[test_case(
    poa_block(113), ex_result, ok(()), 1
    => Ok(());
    "commits block 113"
)]
#[test_case(
    poa_block(113), execution_failure, ok(()), 0
    => Err(execution_failure_error());
    "commit fails if execution fails"
)]
#[test_case(
    poa_block(113), ex_result, verification_failure, 0
    => Err(verification_failure_error());
    "commit fails if verification fails"
)]
#[tokio::test]
async fn execute_and_commit_and_verify_and_execute_block_poa<V, P>(
    sealed_block: SealedBlock,
    block_after_execution: P,
    verifier_result: V,
    commits: usize,
) -> Result<(), Error>
where
    P: Fn() -> ExecutorResult<UncommittedValidationResult<Changes>>
        + Send
        + Clone
        + 'static,
    V: Fn() -> anyhow::Result<()> + Send + Clone + 'static,
{
    // `execute_and_commit` and `verify_and_execute_block` should have the same
    // validation rules(-> test cases) during verification.
    let verify_and_execute_result = verify_and_execute_assert(
        sealed_block.clone(),
        block_after_execution.clone(),
        verifier_result.clone(),
    )
    .await;

    // We tested commit part in the `commit_result_and_execute_and_commit_poa` so setup the
    // databases to always pass the committing part.
    let expected_height: u32 = (*sealed_block.entity.header().height()).into();
    let previous_height = expected_height.saturating_sub(1);
    let mut db = underlying_db(ok(Some(previous_height)), commits)();
    db.expect_storage_transaction()
        .returning(move |_| db_transaction(ok(Some(previous_height)), ok(true))());
    let execute_and_commit_result = execute_and_commit_assert(
        sealed_block,
        db,
        executor(block_after_execution),
        verifier(verifier_result),
    )
    .await;
    assert_eq!(verify_and_execute_result, execute_and_commit_result);
    execute_and_commit_result
}

async fn verify_and_execute_assert<P, V>(
    sealed_block: SealedBlock,
    block_after_execution: P,
    verifier_result: V,
) -> Result<(), Error>
where
    P: Fn() -> ExecutorResult<UncommittedValidationResult<Changes>> + Send + 'static,
    V: Fn() -> anyhow::Result<()> + Send + 'static,
{
    let importer = Importer::default_config(
        MockDatabase::default(),
        executor(block_after_execution),
        verifier(verifier_result),
    );

    importer
        .run_verify_and_execute_block(sealed_block)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn execute_and_commit_already_committed_height_skips_execution_and_releases_guard()
{
    // Tip is 113, so 113 is already committed. Expected next height is 114.
    // This is the shape that held the importer guard for the full execution.
    stale_execute_and_commit(113, 113, 114).await;
}

#[tokio::test]
async fn execute_and_commit_gapped_height_skips_execution_and_releases_guard() {
    // Tip is 111, so the next height is 112. Block 113 does not extend the tip.
    stale_execute_and_commit(113, 111, 112).await;
}

async fn stale_execute_and_commit(block_height: u32, db_height: u32, expected_next: u32) {
    let sealed_block = poa_block(block_height);
    let db = underlying_db(ok(Some(db_height)), 0)();

    let mut executor = MockValidator::default();
    executor
        .expect_validate()
        .times(0)
        .returning(|_| ex_result());
    let mut verifier = MockBlockVerifier::default();
    verifier
        .expect_verify_block_fields()
        .times(0)
        .returning(|_, _| Ok(()));

    let importer = Importer::default_config(db, executor, verifier);

    let started = std::time::Instant::now();
    let result = importer.execute_and_commit(sealed_block).await;
    let elapsed = started.elapsed();

    assert_eq!(
        result,
        Err(Error::IncorrectBlockHeight(
            expected_next.into(),
            block_height.into(),
        ))
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "stale execute_and_commit took {elapsed:?}"
    );
    assert!(
        importer.lock().is_ok(),
        "importer guard still held after stale execute_and_commit"
    );
}

#[tokio::test]
async fn commit_result_already_committed_height_releases_guard() {
    let sealed_block = poa_block(113);
    let db = underlying_db(ok(Some(113)), 0)();
    let mut executor = MockValidator::default();
    executor
        .expect_validate()
        .times(0)
        .returning(|_| ex_result());
    let mut verifier = MockBlockVerifier::default();
    verifier
        .expect_verify_block_fields()
        .times(0)
        .returning(|_, _| Ok(()));
    let importer = Importer::default_config(db, executor, verifier);
    let uncommitted_result = UncommittedResult::new(
        ImportResult::new_from_local(sealed_block, vec![], vec![]),
        Default::default(),
    );

    let started = std::time::Instant::now();
    let result = importer.commit_result(uncommitted_result).await;

    assert_eq!(
        result,
        Err(Error::IncorrectBlockHeight(114u32.into(), 113u32.into()))
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "stale commit_result took {:?}",
        started.elapsed()
    );
    assert!(
        importer.lock().is_ok(),
        "importer guard still held after stale commit_result"
    );
}

#[tokio::test]
async fn commit_result__when_stop_is_requested_then_pending_wait_returns_error() {
    // Given: the only permit is held, as by a subscriber that still has the
    // previous block.
    let db = underlying_db(ok(Some(112)), 0)();
    let importer = Importer::default_config(db, executor(ex_result), verifier(ok(())));
    let _held = importer
        .active_import_results
        .clone()
        .try_acquire_owned()
        .expect("the default config has one permit");
    let uncommitted_result = UncommittedResult::new(
        ImportResult::new_from_local(poa_block(113), vec![], vec![]),
        Default::default(),
    );
    let commit = importer.commit_result(uncommitted_result);
    tokio::pin!(commit);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut commit)
            .await
            .is_err(),
        "commit_result must wait for the permit"
    );

    // When
    importer.stop_pending_commits();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), commit)
        .await
        .expect("the stop request must end the wait");

    // Then: no block was committed (`commit_changes` expects 0 calls).
    assert_eq!(result, Err(Error::PreviousBlockProcessingNotFinished));
    assert!(
        importer.lock().is_ok(),
        "importer guard still held after the stopped commit_result"
    );
}

#[tokio::test]
async fn execute_and_commit__when_stop_is_requested_then_pending_wait_returns_error() {
    // Given
    let mut db = underlying_db(ok(Some(112)), 0)();
    db.expect_storage_transaction()
        .returning(|_| db_transaction(ok(Some(112)), ok(true))());
    let importer = Importer::default_config(db, executor(ex_result), verifier(ok(())));
    let _held = importer
        .active_import_results
        .clone()
        .try_acquire_owned()
        .expect("the default config has one permit");
    let commit = importer.execute_and_commit(poa_block(113));
    tokio::pin!(commit);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut commit)
            .await
            .is_err(),
        "execute_and_commit must wait for the permit"
    );

    // When
    importer.stop_pending_commits();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), commit)
        .await
        .expect("the stop request must end the wait");

    // Then
    assert_eq!(result, Err(Error::PreviousBlockProcessingNotFinished));
    assert!(
        importer.lock().is_ok(),
        "importer guard still held after the stopped execute_and_commit"
    );
}

#[tokio::test]
async fn commit_result__when_stop_is_requested_and_permit_is_free_then_commits() {
    // Given
    let mut db = underlying_db(ok(Some(112)), 1)();
    db.expect_storage_transaction()
        .returning(|_| db_transaction(ok(Some(112)), ok(true))());
    let importer = Importer::default_config(db, executor(ex_result), verifier(ok(())));
    let uncommitted_result = UncommittedResult::new(
        ImportResult::new_from_local(poa_block(113), vec![], vec![]),
        Default::default(),
    );

    // When
    importer.stop_pending_commits();
    let result = importer.commit_result(uncommitted_result).await;

    // Then
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn verify_and_execute_allowed_when_locked() {
    let importer = Importer::default_config(
        MockDatabase::default(),
        executor(ex_result),
        verifier(ok(())),
    );

    let _guard = importer.lock();
    let result = importer.run_verify_and_execute_block(poa_block(13)).await;
    assert!(result.is_ok());
}
