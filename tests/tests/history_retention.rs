//! GraphQL contract of the offline history-retention prune (DEVOPS-1916).
//!
//! Covers the persisted cutoff, pruned-vs-unknown semantics and the off-chain
//! owner transaction index behavior after a prune.

use fuel_core::{
    combined_database::CombinedDatabase,
    fuel_core_graphql_api::storage::{
        blocks::FuelBlockIdsToHeights,
        transactions::{
            OwnedTransactionIndexKey,
            OwnedTransactions,
            TransactionStatuses,
        },
    },
    service::{
        Config,
        FuelService,
    },
};
use fuel_core_client::client::FuelClient;
use fuel_core_storage::{
    StorageAsMut,
    tables::{
        FuelBlocks,
        Transactions as OnChainTransactions,
    },
    transactional::{
        ConflictPolicy,
        StorageChanges,
        StorageTransaction,
    },
};
use fuel_core_types::{
    blockchain::{
        block::CompressedBlock,
        header::BlockHeader,
    },
    fuel_tx::{
        Address,
        Bytes32,
        Transaction,
        UniqueIdentifier,
    },
    fuel_types::BlockHeight,
    services::transaction_status::TransactionExecutionStatus,
    tai64::Tai64,
};
use rand::{
    SeedableRng,
    rngs::StdRng,
};
use serde_json::Value;
use std::{
    sync::Arc,
    time::Duration,
};
use test_helpers::{
    make_tx,
    send_graph_ql_query,
};

const RETENTION_DAYS: u64 = 30;
const RETENTION_SECS: u64 = RETENTION_DAYS * 86_400;
const DAY_SECS: u64 = 86_400;

fn retention() -> Duration {
    Duration::from_secs(RETENTION_SECS)
}

async fn gql(url: &str, query: &str) -> Value {
    let response = send_graph_ql_query(url, query).await;
    serde_json::from_str(&response).expect("GraphQL response must be valid json")
}

fn block_at(height: u32, time: Tai64, tx_ids: Vec<Bytes32>) -> CompressedBlock {
    let mut block = CompressedBlock::default();
    *block.header_mut() = BlockHeader::new_block(height.into(), time);
    *block.transactions_mut() = tx_ids;
    block
}

struct PrunedNode {
    _srv: FuelService,
    db: CombinedDatabase,
    url: String,
    owner: Address,
    tx_old: Bytes32,
    tx_keep: Bytes32,
    old_block_id: String,
}

/// Boots a local node and seeds:
/// - block 2 (older than 30d) with `tx_old`
/// - block 3 (inside the window) with `tx_keep`
///
/// Then runs the offline prune, so the cutoff becomes height 3.
async fn pruned_node() -> PrunedNode {
    let mut db = CombinedDatabase::in_memory();
    let mut config = Config::local_node();
    config.history_retention = Some(retention());

    let srv = FuelService::from_combined_database(db.clone(), config)
        .await
        .expect("node starts");
    let url = format!("http://{}/v1/graphql", srv.bound_address);
    let client = FuelClient::from(srv.bound_address);
    let chain_id = client
        .chain_info()
        .await
        .expect("chain info")
        .consensus_parameters
        .chain_id();

    let mut rng = StdRng::seed_from_u64(42);
    let tx_old_body: Transaction = make_tx(&mut rng, 1, 100_000);
    let tx_keep_body: Transaction = make_tx(&mut rng, 2, 100_000);
    let tx_old = tx_old_body.id(&chain_id);
    let tx_keep = tx_keep_body.id(&chain_id);

    let now = Tai64::now();
    let t_old = Tai64(now.0.saturating_sub(40 * DAY_SECS));
    let t_keep = Tai64(now.0.saturating_sub(3_600));

    let old_block = block_at(2, t_old, vec![tx_old]);
    let keep_block = block_at(3, t_keep, vec![tx_keep]);
    let old_block_id = old_block.id();
    let keep_block_id = keep_block.id();

    {
        // Raw commit (no height-linked metadata update): tests seed sparse
        // heights to mirror a boot-preserved, pruned DB.
        let mut txn = StorageTransaction::transaction(
            db.on_chain().as_ref(),
            ConflictPolicy::Overwrite,
            Default::default(),
        );
        txn.storage_as_mut::<FuelBlocks>()
            .insert(&2u32.into(), &old_block)
            .unwrap();
        txn.storage_as_mut::<FuelBlocks>()
            .insert(&3u32.into(), &keep_block)
            .unwrap();
        txn.storage_as_mut::<OnChainTransactions>()
            .insert(&tx_old, &tx_old_body)
            .unwrap();
        txn.storage_as_mut::<OnChainTransactions>()
            .insert(&tx_keep, &tx_keep_body)
            .unwrap();
        db.on_chain()
            .data
            .commit_changes(None, StorageChanges::Changes(txn.into_changes()))
            .unwrap();
    }

    let owner = Address::from([0x11; 32]);
    {
        let mut txn = StorageTransaction::transaction(
            db.off_chain().as_ref(),
            ConflictPolicy::Overwrite,
            Default::default(),
        );
        txn.storage_as_mut::<FuelBlockIdsToHeights>()
            .insert(&old_block_id, &2u32.into())
            .unwrap();
        txn.storage_as_mut::<FuelBlockIdsToHeights>()
            .insert(&keep_block_id, &3u32.into())
            .unwrap();
        txn.storage_as_mut::<OwnedTransactions>()
            .insert(
                &OwnedTransactionIndexKey::new(&owner, 2u32.into(), 0),
                &tx_old,
            )
            .unwrap();
        txn.storage_as_mut::<OwnedTransactions>()
            .insert(
                &OwnedTransactionIndexKey::new(&owner, 3u32.into(), 0),
                &tx_keep,
            )
            .unwrap();
        txn.storage_as_mut::<TransactionStatuses>()
            .insert(
                &tx_old,
                &TransactionExecutionStatus::Success {
                    block_height: 2u32.into(),
                    time: t_old,
                    result: None,
                    receipts: Arc::new(vec![]),
                    total_gas: 0,
                    total_fee: 0,
                },
            )
            .unwrap();
        txn.storage_as_mut::<TransactionStatuses>()
            .insert(
                &tx_keep,
                &TransactionExecutionStatus::Success {
                    block_height: 3u32.into(),
                    time: t_keep,
                    result: None,
                    receipts: Arc::new(vec![]),
                    total_gas: 0,
                    total_fee: 0,
                },
            )
            .unwrap();
        db.off_chain()
            .data
            .commit_changes(None, StorageChanges::Changes(txn.into_changes()))
            .unwrap();
    }

    let report = db.prune_history(retention(), now).expect("prune succeeds");
    assert_eq!(
        report.prune_before,
        Some(BlockHeight::from(3u32)),
        "report must expose the actual cutoff (first kept height)"
    );

    PrunedNode {
        _srv: srv,
        db,
        url,
        owner,
        tx_old,
        tx_keep,
        old_block_id: old_block_id.to_string(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pruned_node_graphql_contract_is_below_cutoff_only() {
    let node = pruned_node().await;
    let url = node.url.as_str();

    // Below the cutoff: pruned transaction -> named retention error.
    let response = gql(
        url,
        &format!(r#"{{ transaction(id: "{}") {{ id }} }}"#, node.tx_old),
    )
    .await;
    let message = response["errors"][0]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("expected GraphQL error: {response}"));
    assert!(
        message.contains("Transaction outside history retention window (30d)"),
        "unexpected message: {message}"
    );
    assert!(response["data"]["transaction"].is_null());

    // Retained transaction at the cutoff height resolves.
    let response = gql(
        url,
        &format!(r#"{{ transaction(id: "{}") {{ id }} }}"#, node.tx_keep),
    )
    .await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    let expected = format!("0x{}", node.tx_keep);
    assert_eq!(
        response["data"]["transaction"]["id"].as_str(),
        Some(expected.as_str())
    );

    // Unknown transaction id -> null, not a retention error.
    let unknown_tx = Bytes32::from([0xAB; 32]);
    let response = gql(
        url,
        &format!(r#"{{ transaction(id: "{unknown_tx}") {{ id }} }}"#),
    )
    .await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    assert!(response["data"]["transaction"].is_null());

    // Below-cutoff height without a stored block body -> named retention error.
    let response = gql(url, r#"{ block(height: "1") { id } }"#).await;
    let message = response["errors"][0]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("expected GraphQL error: {response}"));
    assert!(
        message.contains("Block outside history retention window (30d)"),
        "unexpected message: {message}"
    );

    // Pruned block with `{ transactions }` -> named retention error, not the
    // raw `resource was not found in table ... Transactions` storage error.
    let response = gql(url, r#"{ block(height: "2") { transactions { id } } }"#).await;
    let message = response["errors"][0]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("expected GraphQL error: {response}"));
    assert!(
        message.contains("history retention window (30d)"),
        "unexpected message: {message}"
    );
    assert!(
        !message.contains("was not found in table"),
        "raw storage error leaked: {message}"
    );

    // Known pruned block id resolves to its height (block header preserved for
    // boot), so its `{ transactions }` gives the same retention error.
    let response = gql(
        url,
        &format!(r#"{{ block(id: "{}") {{ height }} }}"#, node.old_block_id),
    )
    .await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    assert_eq!(response["data"]["block"]["height"].as_str(), Some("2"));

    // Block height above the tip -> null, like a live node.
    let response = gql(url, r#"{ block(height: "99999999") { id } }"#).await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    assert!(response["data"]["block"].is_null());

    // Unknown block id -> null, not a retention error.
    let unknown_block = Bytes32::from([0xCD; 32]);
    let response = gql(
        url,
        &format!(r#"{{ block(id: "{unknown_block}") {{ id }} }}"#),
    )
    .await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    assert!(response["data"]["block"].is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn transactions_by_owner_starts_at_cutoff_and_skips_deleted_keys() {
    let node = pruned_node().await;

    // Simulate a leftover owner-index key below the cutoff (e.g. an
    // un-compacted/deleted key whose transaction body is gone). Forward
    // iteration must start at the stored cutoff, not step over it.
    let missing_tx = Bytes32::from([0xEF; 32]);
    {
        let mut txn = StorageTransaction::transaction(
            node.db.off_chain().as_ref(),
            ConflictPolicy::Overwrite,
            Default::default(),
        );
        txn.storage_as_mut::<OwnedTransactions>()
            .insert(
                &OwnedTransactionIndexKey::new(&node.owner, 1u32.into(), 0),
                &missing_tx,
            )
            .unwrap();
        node.db
            .off_chain()
            .data
            .commit_changes(None, StorageChanges::Changes(txn.into_changes()))
            .unwrap();
    }

    let response = gql(
        node.url.as_str(),
        &format!(
            r#"{{ transactionsByOwner(owner: "{}", first: 10) {{
                edges {{ node {{ id }} }}
                pageInfo {{ hasNextPage }}
            }} }}"#,
            node.owner
        ),
    )
    .await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    let edges = response["data"]["transactionsByOwner"]["edges"]
        .as_array()
        .expect("edges array");
    assert_eq!(edges.len(), 1, "only the retained owner tx is returned");
    let expected = format!("0x{}", node.tx_keep);
    assert_eq!(edges[0]["node"]["id"].as_str(), Some(expected.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
async fn db_without_stored_cutoff_returns_null_instead_of_retention_error() {
    // A database pruned by an older image has no stored cutoff: missing
    // blocks/txs must return null instead of an unprovable retention error.
    let db = CombinedDatabase::in_memory();
    let mut config = Config::local_node();
    config.history_retention = Some(retention());
    let srv = FuelService::from_combined_database(db, config)
        .await
        .expect("node starts");
    let url = format!("http://{}/v1/graphql", srv.bound_address);

    let unknown_tx = Bytes32::from([0xAB; 32]);
    let response = gql(
        &url,
        &format!(r#"{{ transaction(id: "{unknown_tx}") {{ id }} }}"#),
    )
    .await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    assert!(response["data"]["transaction"].is_null());

    let response = gql(&url, r#"{ block(height: "1") { id } }"#).await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    assert!(response["data"]["block"].is_null());

    let response = gql(&url, r#"{ block(height: "99999999") { id } }"#).await;
    assert!(
        response.get("errors").is_none(),
        "unexpected errors: {response}"
    );
    assert!(response["data"]["block"].is_null());
}
