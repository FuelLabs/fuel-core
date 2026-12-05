use fuel_core::{
    chain_config::{
        LastBlockConfig,
        StateConfig,
    },
    database::Database,
    service::{
        Config,
        FuelService,
    },
};
use fuel_core_client::client::{
    FuelClient,
    pagination::{
        PageDirection,
        PaginationRequest,
    },
    types::TransactionStatus,
};
use fuel_core_executor::executor::max_tx_count;
use fuel_core_poa::Trigger;
use fuel_core_storage::{
    StorageAsMut,
    tables::{
        FuelBlocks,
        SealedBlockConsensus,
    },
    transactional::WriteTransaction,
    vm_storage::VmStorageRequirements,
};
use fuel_core_txpool::config::{
    HeavyWorkConfig,
    PoolLimits,
};
use fuel_core_types::{
    blockchain::{
        block::CompressedBlock,
        consensus::Consensus,
    },
    fuel_tx::*,
    fuel_types::BlockHeight,
    secrecy::ExposeSecret,
    signer::SignMode,
    tai64::Tai64,
};
use futures::StreamExt;
use itertools::{
    Itertools,
    rev,
};
use rand::{
    SeedableRng,
    prelude::StdRng,
};
use rstest::rstest;
use serde_json::{
    Value,
    json,
};
use std::{
    ops::Deref,
    time::Duration,
};
use test_helpers::{
    client_ext::ClientExt,
    make_tx,
    send_graph_ql_query,
};

#[tokio::test]
async fn block() {
    // setup test data in the node
    let mut block = CompressedBlock::default();
    let height = 1.into();
    block.header_mut().set_block_height(height);
    let mut db = Database::default();
    // setup server & client
    let srv = FuelService::from_database(db.clone(), Config::local_node())
        .await
        .unwrap();
    let client = FuelClient::from(srv.bound_address);

    let mut transaction = db.write_transaction();
    transaction
        .storage::<FuelBlocks>()
        .insert(&height, &block)
        .unwrap();
    transaction
        .storage::<SealedBlockConsensus>()
        .insert(&height, &Consensus::PoA(Default::default()))
        .unwrap();
    transaction.commit().unwrap();

    // run test
    let block = client.block_by_height(height).await.unwrap();
    assert!(block.is_some());
}

#[tokio::test]
async fn block_by_height_returns_genesis_block() {
    // Given
    let block_height_of_last_block_before_regenesis = 13u32.into();
    let config = Config::local_node_with_state_config(StateConfig {
        last_block: Some(LastBlockConfig {
            block_height: block_height_of_last_block_before_regenesis,
            state_transition_version: 0,
            ..Default::default()
        }),
        ..StateConfig::local_testnet()
    });

    // When
    let srv = FuelService::from_database(Database::default(), config)
        .await
        .unwrap();

    // Then
    let client = FuelClient::from(srv.bound_address);
    let block_height_of_new_genesis_block =
        block_height_of_last_block_before_regenesis.succ().unwrap();
    let block = client
        .block_by_height(block_height_of_new_genesis_block)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(block.header.height, 14);
    assert!(matches!(
        block.consensus,
        fuel_core_client::client::types::Consensus::Genesis(_)
    ));
}

#[tokio::test]
async fn produce_block() {
    let config = Config::local_node();

    let srv = FuelService::from_database(Database::default(), config.clone())
        .await
        .unwrap();

    let client = FuelClient::from(srv.bound_address);

    let tx = Transaction::default_test_tx();
    let status = client.submit_and_await_commit(&tx).await.unwrap();

    if let TransactionStatus::Success { block_height, .. } = status {
        let block = client.block_by_height(block_height).await.unwrap().unwrap();
        let actual_pub_key = block.block_producer().unwrap();
        let block_height: u32 = block.header.height;
        assert_eq!(block_height, 1);

        match config.consensus_signer {
            SignMode::Key(key) => {
                let expected_pub_key = key.expose_secret().deref().public_key();
                assert_eq!(*actual_pub_key, expected_pub_key);
            }
            _ => panic!("config must have a consensus signing key"),
        }
    } else {
        panic!("Wrong tx status");
    };
}

#[tokio::test]
async fn produce_block_manually() {
    let db = Database::default();

    let config = Config::local_node();

    let srv = FuelService::from_database(db, config.clone())
        .await
        .unwrap();

    let client = FuelClient::from(srv.bound_address);

    let new_height = client.produce_blocks(1, None).await.unwrap();

    assert_eq!(1, *new_height);
    let block = client.block_by_height(1.into()).await.unwrap().unwrap();
    assert_eq!(block.header.height, 1);
    let actual_pub_key = block.block_producer().unwrap();
    match config.consensus_signer {
        SignMode::Key(key) => {
            let expected_pub_key = key.expose_secret().deref().public_key();
            assert_eq!(*actual_pub_key, expected_pub_key);
        }
        _ => panic!("config must have a consensus signing key"),
    }
}

#[tokio::test]
async fn produce_block_negative() {
    let db = Database::default();

    let config = Config {
        debug: false,
        ..Config::local_node()
    };
    let srv = FuelService::from_database(db, config).await.unwrap();

    let client = FuelClient::from(srv.bound_address);

    let new_height = client.produce_blocks(5, None).await;

    assert_eq!(
        "Response errors; `debug` must be enabled to use this endpoint",
        new_height.err().unwrap().to_string()
    );
}

#[tokio::test]
async fn produce_block_custom_time() {
    let db = Database::default();

    let mut config = Config::local_node();
    config.block_production = Trigger::Interval {
        block_time: Duration::from_secs(10),
    };

    let srv = FuelService::from_database(db.clone(), config)
        .await
        .unwrap();

    let client = FuelClient::from(srv.bound_address);
    let start_timestamp = Tai64::UNIX_EPOCH.0 + 100u64;
    let new_height = client
        .produce_blocks(5, Some(start_timestamp))
        .await
        .unwrap();

    assert_eq!(5, *new_height);

    assert_eq!(db.block_time(&1u32.into()).unwrap().0, start_timestamp);
    assert_eq!(db.block_time(&2u32.into()).unwrap().0, start_timestamp + 10);
    assert_eq!(db.block_time(&3u32.into()).unwrap().0, start_timestamp + 20);
    assert_eq!(db.block_time(&4u32.into()).unwrap().0, start_timestamp + 30);
    assert_eq!(db.block_time(&5u32.into()).unwrap().0, start_timestamp + 40);
}

#[tokio::test]
async fn produce_block_bad_start_time() {
    let db = Database::default();

    let config = Config::local_node();

    let srv = FuelService::from_database(db.clone(), config)
        .await
        .unwrap();

    let client = FuelClient::from(srv.bound_address);

    // produce block with current timestamp
    let _ = client.produce_blocks(1, None).await.unwrap();

    // try producing block with an earlier timestamp
    let err = client
        .produce_blocks(1, Some(100u64))
        .await
        .expect_err("Completed unexpectedly");
    assert!(err.to_string().starts_with(
        "Response errors; The block timestamp should monotonically increase"
    ));
}

#[tokio::test]
async fn produce_block_overflow_time() {
    let db = Database::default();

    let mut config = Config::local_node();

    config.block_production = Trigger::Interval {
        block_time: Duration::from_secs(10),
    };

    let srv = FuelService::from_database(db.clone(), config)
        .await
        .unwrap();

    let client = FuelClient::from(srv.bound_address);

    let err = client
        .produce_blocks(2, Some(u64::MAX))
        .await
        .expect_err("Completed unexpectedly");
    assert!(err.to_string().starts_with(
        "Response errors; The provided time parameters lead to an overflow"
    ));
}

#[tokio::test]
async fn new_blocks_subscription_returns_blocks() {
    let mut config = Config::local_node();
    config.block_production = Trigger::Instant;
    config.debug = true;

    let srv = FuelService::from_database(Database::default(), config)
        .await
        .unwrap();

    let client = FuelClient::from(srv.bound_address);

    // Given
    let mut new_blocks = client.new_blocks_subscription().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1000)).await;

    // When
    client.produce_blocks(1, None).await.unwrap();

    // Then
    let block_1 = new_blocks.next().await.unwrap().unwrap();
    assert_eq!(*block_1.sealed_block.entity.header().height(), 1u32.into());
}

#[rstest]
#[tokio::test]
async fn block_connection_5(
    #[values(PageDirection::Forward, PageDirection::Backward)]
    pagination_direction: PageDirection,
) {
    let config = Config::local_node();

    // setup server & client
    let srv = FuelService::from_database(Default::default(), config)
        .await
        .unwrap();
    let client = FuelClient::from(srv.bound_address);
    // setup test data in the node
    client.produce_blocks(9, None).await.unwrap();

    // run test
    let blocks = client
        .blocks(PaginationRequest {
            cursor: None,
            results: 5,
            direction: pagination_direction,
        })
        .await
        .unwrap();

    assert!(!blocks.results.is_empty());
    assert!(blocks.cursor.is_some());

    // Blocks are typically requested in descending order (latest
    // first), but we're returning them in ascending order to keep
    // this query in line with the GraphQL API specs and other queries.
    match pagination_direction {
        PageDirection::Forward => {
            assert_eq!(
                blocks
                    .results
                    .into_iter()
                    .map(|b| b.header.height)
                    .collect_vec(),
                (0..5).collect_vec()
            );
        }
        PageDirection::Backward => {
            assert_eq!(
                blocks
                    .results
                    .into_iter()
                    .map(|b| b.header.height)
                    .collect_vec(),
                rev(5..10).collect_vec()
            );
        }
    };
}

#[tokio::test]
async fn missing_first_and_last_parameters_returns_an_error() {
    let query = r#"
        query {
          transactions(before: "00000000#0x00"){
            __typename
          }
        }
    "#;

    let node = FuelService::new_node(Config::local_node()).await.unwrap();
    let url = format!("http://{}/v1/graphql", node.bound_address);

    let result = send_graph_ql_query(&url, query).await;
    assert!(result.contains("The queries for the whole range is not supported"));
}
#[tokio::test]
async fn get_full_block_with_tx() {
    let srv = FuelService::from_database(Database::default(), Config::local_node())
        .await
        .unwrap();

    let client = FuelClient::from(srv.bound_address);
    let tx = Transaction::default_test_tx();
    client.submit_and_await_commit(&tx).await.unwrap();

    let block = client.full_block_by_height(1).await.unwrap().unwrap();
    assert_eq!(block.header.height.0, 1);
    assert_eq!(block.transactions.len(), 2 /* mint + our tx */);
}

const BLOCK_TRANSACTION_PAGE_FIELDS: &str = "
    edges { cursor node { id } }
    pageInfo { startCursor endCursor hasNextPage hasPreviousPage }
";

async fn block_transaction_page(url: &str, height: u32, arguments: &str) -> Value {
    let query = format!(
        r#"{{ block(height: "{height}") {{
            transactionsConnection{arguments} {{ {BLOCK_TRANSACTION_PAGE_FIELDS} }}
        }} }}"#,
    );
    let result = send_graph_ql_query(url, &query).await;
    serde_json::from_str(&result).unwrap()
}

#[tokio::test]
async fn block_transactions_connection_pages_in_block_order() {
    let mut config = Config::local_node();
    config.block_production = Trigger::Never;
    config.graphql_config.database_batch_size = 32;
    let srv = FuelService::from_database(Database::default(), config)
        .await
        .unwrap();
    let client = FuelClient::from(srv.bound_address);
    let url = format!("http://{}/v1/graphql", srv.bound_address);

    let mut rng = StdRng::seed_from_u64(2322);
    for i in 0..102 {
        client.submit(&make_tx(&mut rng, i, 100_000)).await.unwrap();
    }
    client.produce_blocks(2, None).await.unwrap();

    let query = format!(
        r#"query Page($first: Int) {{ block(height: "1") {{
            transactionIds
            transactions {{ id }}
            transactionsConnection(first: $first) {{ {BLOCK_TRANSACTION_PAGE_FIELDS} }}
        }} }}"#,
    );
    let result = send_graph_ql_query(&url, &query).await;
    let response: Value = serde_json::from_str(&result).unwrap();
    assert!(response.get("errors").is_none(), "{response}");
    let block = &response["data"]["block"];
    let expected_ids = block["transactionIds"].as_array().unwrap();
    assert_eq!(expected_ids.len(), 103);
    let legacy_ids: Vec<_> = block["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tx| &tx["id"])
        .collect();
    assert!(legacy_ids.into_iter().eq(expected_ids));

    let first = &block["transactionsConnection"];
    let end_cursor = &first["pageInfo"]["endCursor"];
    let second =
        block_transaction_page(&url, 1, &format!("(first: 100, after: {end_cursor})"))
            .await;
    assert!(second.get("errors").is_none(), "{second}");
    let second = &second["data"]["block"]["transactionsConnection"];

    for (page, ids, previous, next) in [
        (first, &expected_ids[..100], false, true),
        (second, &expected_ids[100..], true, false),
    ] {
        let edges = page["edges"].as_array().unwrap();
        assert!(edges.iter().map(|edge| &edge["node"]["id"]).eq(ids));
        assert_eq!(page["pageInfo"]["hasPreviousPage"], previous);
        assert_eq!(page["pageInfo"]["hasNextPage"], next);
        assert_eq!(page["pageInfo"]["startCursor"], edges[0]["cursor"]);
        assert_eq!(
            page["pageInfo"]["endCursor"],
            edges[edges.len() - 1]["cursor"]
        );
    }

    let first_cursor = &first["pageInfo"]["startCursor"];
    let response =
        block_transaction_page(&url, 1, &format!("(first: 1, after: {first_cursor})"))
            .await;
    assert!(response.get("errors").is_none(), "{response}");
    let page = &response["data"]["block"]["transactionsConnection"];
    assert_eq!(page["edges"][0]["node"]["id"], expected_ids[1]);
    assert_eq!(page["pageInfo"]["hasPreviousPage"], true);

    let foreign =
        block_transaction_page(&url, 2, &format!("(after: {first_cursor})")).await;
    assert_eq!(
        foreign["errors"][0]["message"],
        "Invalid block transaction cursor"
    );

    let last_cursor = &second["pageInfo"]["endCursor"];
    for (height, arguments, previous, next) in [
        (0, String::new(), false, false),
        (1, format!("(after: {last_cursor})"), true, false),
        (1, "(first: 0)".to_owned(), false, true),
    ] {
        let response = block_transaction_page(&url, height, &arguments).await;
        assert!(response.get("errors").is_none(), "{response}");
        assert_eq!(
            response["data"]["block"]["transactionsConnection"],
            json!({
                "edges": [],
                "pageInfo": { "startCursor": null, "endCursor": null,
                    "hasPreviousPage": previous, "hasNextPage": next },
            }),
        );
    }
}

#[tokio::test]
async fn block_transactions_connection_checks_arguments_and_complexity() {
    let srv = FuelService::from_database(Database::default(), Config::local_node())
        .await
        .unwrap();
    let client = FuelClient::from(srv.bound_address);
    client.produce_blocks(1, None).await.unwrap();
    let url = format!("http://{}/v1/graphql", srv.bound_address);

    for (arguments, error) in [
        ("(first: -1)", "`first` must be non-negative"),
        (r#"(after: "invalid!")"#, "Invalid block transaction cursor"),
    ] {
        let response = block_transaction_page(&url, 1, arguments).await;
        assert_eq!(response["errors"][0]["message"], error);
    }

    let query = r#"{ blocks(last: 1) {
        nodes { transactionsConnection { nodes { rawPayload } } }
    } }"#;
    let result = send_graph_ql_query(&url, query).await;
    let response: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(response["errors"][0]["message"], "Query is too complex.");

    let query =
        query.replace("transactionsConnection", "transactionsConnection(first: 1)");
    let result = send_graph_ql_query(&url, &query).await;
    let response: Value = serde_json::from_str(&result).unwrap();
    assert!(response.get("errors").is_none(), "{response}");
    let payload = &response["data"]["blocks"]["nodes"][0]["transactionsConnection"]["nodes"]
        [0]["rawPayload"];
    assert!(payload.as_str().unwrap().starts_with("0x"));
}

#[tokio::test]
async fn too_many_transactions_are_split_in_blocks() {
    // Given
    let max_gas_limit = 50_000_000;
    let mut rng = StdRng::seed_from_u64(2322);

    let local_node_config = Config::local_node();
    let txpool = fuel_core_txpool::config::Config {
        pool_limits: PoolLimits {
            max_txs: 2_000_000,
            max_gas: u64::MAX,
            max_bytes_size: usize::MAX,
        },
        heavy_work: HeavyWorkConfig {
            number_threads_to_verify_transactions: 4,
            number_threads_p2p_sync: 0,
            size_of_verification_queue: u16::MAX as usize,
            size_of_p2p_sync_queue: 1,
        },
        ..local_node_config.txpool
    };
    let chain_config = local_node_config.snapshot_reader.chain_config().clone();
    let mut consensus_parameters = chain_config.consensus_parameters;
    consensus_parameters.set_block_gas_limit(u64::MAX);
    consensus_parameters
        .set_block_transaction_size_limit(u64::MAX)
        .expect("should be able to set the limit");
    let snapshot_reader = local_node_config.snapshot_reader.with_chain_config(
        fuel_core::chain_config::ChainConfig {
            consensus_parameters,
            ..chain_config
        },
    );

    let patched_node_config = Config {
        block_production: Trigger::Never,
        txpool,
        snapshot_reader,
        ..local_node_config
    };

    let srv = FuelService::new_node(patched_node_config).await.unwrap();
    let client = FuelClient::from(srv.bound_address);

    let tx_count: u64 = max_tx_count() as u64 + 100;
    let txs = (1..=tx_count)
        .map(|i| make_tx(&mut rng, i, max_gas_limit))
        .collect_vec();

    // When
    for tx in txs.iter() {
        let _tx_id = client.submit(tx).await.unwrap();
    }

    // Then
    let _last_block_height: u32 = client.produce_blocks(2, None).await.unwrap().into();
    let second_last_block = client
        .block_by_height(BlockHeight::from(1))
        .await
        .unwrap()
        .expect("Second last block should be defined");
    let last_block = client
        .block_by_height(BlockHeight::from(2))
        .await
        .unwrap()
        .expect("Last Block should be defined");

    assert_eq!(
        second_last_block.transactions.len(),
        max_tx_count() as usize + 1 // Mint transaction for one block
    );
    assert_eq!(
        last_block.transactions.len(),
        (tx_count as usize - (max_tx_count() as usize)) + 1 /* Mint transaction for second block */
    );
}
