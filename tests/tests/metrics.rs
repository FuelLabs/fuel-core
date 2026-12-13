use fuel_core::service::{
    Config,
    DbType,
    FuelService,
};
use fuel_core_client::client::FuelClient;
use fuel_core_types::{
    fuel_asm::*,
    fuel_tx::*,
};
use itertools::Itertools;
use std::path::PathBuf;
use tempfile::TempDir;
use test_helpers::{
    fuel_core_driver::FuelCoreDriver,
    send_graph_ql_query,
};

#[tokio::test]
async fn test_metrics_endpoint() {
    let mut config = Config::local_node();
    let tmp_dir = TempDir::new().unwrap();

    config.combined_db_config.database_path = tmp_dir.path().to_path_buf();
    config.combined_db_config.database_type = DbType::RocksDb;
    // setup server & client
    let srv = FuelService::new_node(config).await.unwrap();

    let client = FuelClient::from(srv.bound_address);
    let owner = Address::default();
    let asset_id = AssetId::new([1u8; 32]);
    // Should generate some database reads
    client.balance(&owner, Some(&asset_id)).await.unwrap();

    let script = [
        op::addi(0x10, RegId::ZERO, 0xca),
        op::addi(0x11, RegId::ZERO, 0xba),
        op::log(0x10, 0x11, RegId::ZERO, RegId::ZERO),
        op::ret(RegId::ONE),
    ];
    let script: Vec<u8> = script
        .iter()
        .flat_map(|op| u32::from(*op).to_be_bytes())
        .collect();

    client
        .submit_and_await_commit(
            &TransactionBuilder::script(script, vec![])
                .script_gas_limit(1000000)
                .add_fee_input()
                .finalize_as_transaction(),
        )
        .await
        .unwrap();

    let resp = reqwest::get(format!("http://{}/v1/metrics", srv.bound_address))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let categories = resp.split('\n').collect::<Vec<&str>>();

    srv.send_stop_signal_and_await_shutdown().await.unwrap();

    // Gt check exists because testing can be weird with multiple instances running
    assert!(categories.len() >= 16);
}

#[tokio::test]
async fn metrics_include_real_query_name_instead_of_alias() {
    let node = FuelService::new_node(Config::local_node()).await.unwrap();
    let url = format!("http://{}/v1/graphql", node.bound_address);

    // Given
    const ALIAS: &str = "bbbbblooooocks";
    let query = r#"
        query {
          bbbbblooooocks: blocks(first: 1) {
            nodes {
              transactions {
                id
              }
            }
          }
        }
    "#;

    // When
    send_graph_ql_query(&url, query).await;

    // Then
    let resp = reqwest::get(format!("http://{}/v1/metrics", node.bound_address))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!resp.contains(ALIAS))
}

/// The metrics registry is global for the process, so the restarted node has to run in
/// its own process. Otherwise, the registry also contains the metrics of the databases
/// opened before the restart and by other tests.
#[tokio::test(flavor = "multi_thread")]
async fn metrics_are_exposed_once_after_restart() {
    const TEST_NAME: &str = "metrics::metrics_are_exposed_once_after_restart";
    const DB_PATH_ENV: &str = "FUEL_CORE_TEST_RESTARTED_NODE_DB_PATH";

    if let Some(db_path) = std::env::var_os(DB_PATH_ENV) {
        return assert_restarted_node_exposes_metrics_once(db_path.into()).await;
    }

    // Given
    let driver = FuelCoreDriver::spawn(&["--debug", "--poa-instant", "true"])
        .await
        .unwrap();
    driver.client.produce_blocks(1, None).await.unwrap();
    let db_dir = driver.kill().await;

    // When
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(DB_PATH_ENV, db_dir.path())
        .output()
        .unwrap();

    // Then
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
}

async fn assert_restarted_node_exposes_metrics_once(db_path: PathBuf) {
    let mut config = Config::local_node();
    config.combined_db_config.database_path = db_path;
    config.combined_db_config.database_type = DbType::RocksDb;
    let node = FuelService::new_node(config).await.unwrap();

    let metrics = reqwest::get(format!("http://{}/v1/metrics", node.bound_address))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    node.send_stop_signal_and_await_shutdown().await.unwrap();

    let series = metrics
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.rsplit_once(' ').map(|(series, _value)| series))
        .collect_vec();
    let duplicates = series.iter().duplicates().collect_vec();

    assert!(series.contains(&"on_chain_Database_Reads_total"));
    assert!(
        duplicates.is_empty(),
        "{} series are exposed more than once: {duplicates:?}",
        duplicates.len()
    );
}
