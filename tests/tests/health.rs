use fuel_core::{
    combined_database::CombinedDatabase,
    database::Database,
    service::{
        Config,
        FuelService,
    },
    state::rocks_db::DatabaseConfig,
};
use fuel_core_client::client::FuelClient;
use fuel_core_types::fuel_asm::op;
use test_helpers::{
    assemble_tx::AssembleAndRunTx,
    config_with_fee,
    default_signing_wallet,
};

#[tokio::test]
async fn health() {
    let srv = FuelService::from_database(Database::default(), Config::local_node())
        .await
        .unwrap();
    let client = FuelClient::from(srv.bound_address);

    let health = client.health().await.unwrap();
    assert!(health);
}

#[tokio::test]
async fn ready_endpoint_reports_ready_once_started_and_synced() {
    let srv = FuelService::from_database(Database::default(), Config::local_node())
        .await
        .unwrap();

    let client = reqwest::Client::new();
    let url = format!("http://{}/v1/ready", srv.bound_address);
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(30);
    let body: serde_json::Value = loop {
        let response = client.get(&url).send().await.unwrap();
        let body: serde_json::Value = response.json().await.unwrap();
        if body["ready"] == true {
            break body;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for /v1/ready; last body: {body}"
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
    };

    assert_eq!(body["ready"], true);
    assert_eq!(body["services_started"], true);
    assert_eq!(body["off_chain_indexer_ready"], true);
    assert_eq!(body["poa_enabled"], true);
    assert_eq!(body["synced"], true);
}

#[cfg(feature = "default")]
#[tokio::test]
async fn can_restart_node() {
    use tempfile::TempDir;
    let tmp_dir = TempDir::new().unwrap();

    // start node once
    {
        let database = Database::open_rocksdb(
            tmp_dir.path(),
            Default::default(),
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();
        let first_startup = FuelService::from_database(database, Config::local_node())
            .await
            .unwrap();
        first_startup
            .send_stop_signal_and_await_shutdown()
            .await
            .unwrap();
    }

    {
        let database = Database::open_rocksdb(
            tmp_dir.path(),
            Default::default(),
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();
        let _second_startup = FuelService::from_database(database, Config::local_node())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn can_restart_node_with_transactions() {
    let tmp_dir = tempfile::TempDir::new().unwrap();

    {
        // Given
        let database = CombinedDatabase::open(
            tmp_dir.path(),
            Default::default(),
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();
        let service = FuelService::from_combined_database(database, config_with_fee())
            .await
            .unwrap();
        let client = FuelClient::from(service.bound_address);
        client.health().await.unwrap();

        for _ in 0..5 {
            client
                .run_script(vec![op::ret(1)], vec![], default_signing_wallet())
                .await
                .unwrap();
        }

        service.send_stop_signal_and_await_shutdown().await.unwrap();
    }

    {
        // When
        let database = CombinedDatabase::open(
            tmp_dir.path(),
            Default::default(),
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();
        let service = FuelService::from_combined_database(database, Config::local_node())
            .await
            .unwrap();
        let client = FuelClient::from(service.bound_address);

        // Then
        client.health().await.unwrap();
        service.send_stop_signal_and_await_shutdown().await.unwrap();
    }
}
