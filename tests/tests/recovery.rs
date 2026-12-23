#![allow(non_snake_case)]

use clap::Parser;
use fuel_core::{
    database::{
        Database,
        database_description::off_chain::OffChain,
    },
    fuel_core_graphql_api::storage::Column,
};
use fuel_core_storage::{
    iter::{
        IterDirection,
        IterableStore,
    },
    kv_store::Value,
    transactional::HistoricalView,
};
use fuel_core_types::fuel_types::BlockHeight;
use proptest::{
    prelude::{
        Just,
        ProptestConfig,
    },
    prop_compose,
    proptest,
};
use rand::{
    Rng,
    SeedableRng,
    rngs::StdRng,
};
use test_helpers::{
    assemble_tx::AssembleAndRunTx,
    counter_contract,
    default_signing_wallet,
    fuel_core_driver::FuelCoreDriver,
    mint_contract,
};

#[tokio::test(flavor = "multi_thread")]
async fn off_chain_worker_can_recover_on_start_up_when_is_behind() -> anyhow::Result<()> {
    const HEIGHTS: u32 = 100;
    let driver = FuelCoreDriver::spawn(&[
        "--debug",
        "--poa-instant",
        "true",
        "--state-rewind-duration",
        "7d",
    ])
    .await?;

    // Given
    driver.client.produce_blocks(HEIGHTS, None).await?;
    let database = &driver.node.shared.database;
    assert_eq!(
        database.on_chain().latest_height(),
        Some(BlockHeight::new(HEIGHTS))
    );
    for _ in 0..HEIGHTS {
        database.off_chain().rollback_last_block()?;
    }
    assert!(database.on_chain().latest_height() > database.off_chain().latest_height());
    let temp_dir = driver.kill().await;

    // When — off-chain catch-up runs after into_task reports started, so the
    // node can come up (and PoA can run) while indexes are still behind.
    let recovered_driver = FuelCoreDriver::spawn_with_directory(
        temp_dir,
        &[
            "--debug",
            "--poa-instant",
            "true",
            "--state-rewind-duration",
            "7d",
        ],
    )
    .await?;

    // Then
    let recovered_database = &recovered_driver.node.shared.database;
    assert_eq!(
        recovered_database.on_chain().latest_height(),
        Some(BlockHeight::new(HEIGHTS))
    );
    let target = Some(BlockHeight::new(HEIGHTS));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while recovered_database.off_chain().latest_height() != target {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "off-chain did not catch up to {:?}; still at {:?}",
            target,
            recovered_database.off_chain().latest_height()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(recovered_database.off_chain().latest_height(), target);

    recovered_driver.kill().await;
    Ok(())
}

/// The metadata columns are left out because restarting a node can change them.
fn index_entries(database: &Database<OffChain>) -> Vec<(Column, Vec<u8>, Value)> {
    enum_iterator::all::<Column>()
        .filter(|column| !matches!(column, Column::Metadata | Column::GenesisMetadata))
        .flat_map(|column| {
            database
                .iter_store(column, None, None, IterDirection::Forward)
                .map(move |entry| {
                    let (key, value) = entry.unwrap();
                    (column, key, value)
                })
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn off_chain_worker_rebuilds_the_same_index_when_is_behind() -> anyhow::Result<()> {
    const ARGS: &[&str] = &[
        "--debug",
        "--poa-instant",
        "true",
        "--state-rewind-duration",
        "7d",
        "--off-chain-catch-up-parallel-blocks",
        "8",
    ];
    let mut rng = StdRng::seed_from_u64(1234);
    let driver = FuelCoreDriver::spawn_feeless(ARGS).await?;
    let client = &driver.client;
    let database = &driver.node.shared.database;

    // Given
    let chain_info = client.chain_info().await?;
    let base_asset_id = *chain_info.consensus_parameters.base_asset_id();
    let (_, counter) = counter_contract::deploy(client, &mut rng).await;
    let (_, minter) = mint_contract::deploy(client, &mut rng).await;
    for _ in 0..20 {
        counter_contract::increment(client, &mut rng, counter).await;
        let sub_asset_id = rng.r#gen();
        mint_contract::mint(client, &mut rng, minter, sub_asset_id, 100).await;
        client
            .run_transfer(
                default_signing_wallet(),
                vec![(rng.r#gen(), base_asset_id, 1)],
            )
            .await?;
    }
    let expected = index_entries(database.off_chain());
    while database.off_chain().latest_height() > Some(0.into()) {
        database.off_chain().rollback_last_block()?;
    }
    assert!(index_entries(database.off_chain()) != expected);
    let temp_dir = driver.kill().await;

    // When
    let driver = FuelCoreDriver::spawn_feeless_with_directory(temp_dir, ARGS).await?;
    let database = &driver.node.shared.database;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while database.off_chain().latest_height() != database.on_chain().latest_height()
        {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await?;

    // Then
    assert!(index_entries(database.off_chain()) == expected);

    driver.kill().await;
    Ok(())
}

prop_compose! {
    fn height_and_lower_height()(height in 2..15u32)(height in Just(height), lower_height in 1..height) -> (u32, u32) {
        (height, lower_height)
    }
}

async fn _gas_price_updater__can_recover_on_startup_when_gas_price_db_is_ahead(
    height: u32,
    lower_height: u32,
) -> anyhow::Result<()> {
    let driver = FuelCoreDriver::spawn(&[
        "--debug",
        "--poa-instant",
        "true",
        "--state-rewind-duration",
        "7d",
    ])
    .await?;

    // Given
    driver.client.produce_blocks(height, None).await?;
    let database = &driver.node.shared.database;
    assert_eq!(
        database.on_chain().latest_height(),
        Some(BlockHeight::new(height))
    );
    let temp_dir = driver.kill().await;
    let target_block_height = lower_height.to_string();
    let args = [
        "_IGNORED_",
        "--db-path",
        temp_dir.path().to_str().unwrap(),
        "--target-block-height",
        target_block_height.as_str(),
    ];
    let command = fuel_core_bin::cli::rollback::Command::parse_from(args);
    tracing::info!("Rolling back to block {}", target_block_height);
    fuel_core_bin::cli::rollback::exec(command).await?;

    // When
    let recovered_driver = FuelCoreDriver::spawn_with_directory(
        temp_dir,
        &[
            "--debug",
            "--poa-instant",
            "true",
            "--state-rewind-duration",
            "7d",
        ],
    )
    .await?;

    // Then
    let recovered_database = &recovered_driver.node.shared.database;
    let actual_onchain_height = recovered_database.on_chain().latest_height().unwrap();
    let expected_onchain_height = BlockHeight::new(lower_height);

    let actual_gas_price_height = recovered_database
        .gas_price()
        .latest_height()
        .unwrap_or(0.into()); // Gas price metadata never gets written for block 0
    let expected_gas_price_height = BlockHeight::new(lower_height);

    assert_eq!(actual_onchain_height, expected_onchain_height);
    assert_eq!(actual_gas_price_height, expected_gas_price_height);

    recovered_driver.kill().await;
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10))]
    #[test]
    fn gas_price_updater__can_recover_on_startup_when_gas_price_db_is_ahead((height, lower_height) in height_and_lower_height()) {
        let rt = multithreaded_runtime();
        rt.block_on(
            _gas_price_updater__can_recover_on_startup_when_gas_price_db_is_ahead(height, lower_height)
        ).unwrap()
    }
}
async fn _gas_price_updater__can_recover_on_startup_when_gas_price_db_is_behind(
    height: u32,
    lower_height: u32,
) -> anyhow::Result<()> {
    let driver = FuelCoreDriver::spawn(&[
        "--debug",
        "--poa-instant",
        "true",
        "--state-rewind-duration",
        "7d",
    ])
    .await?;

    // Given
    driver.client.produce_blocks(height, None).await?;
    let database = &driver.node.shared.database;
    assert_eq!(
        database.on_chain().latest_height(),
        Some(BlockHeight::new(height))
    );

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let diff = height - lower_height;
    for _ in 0..diff {
        let _ = database.gas_price().rollback_last_block();
    }
    assert!(
        database.on_chain().latest_height() > database.gas_price().latest_height(),
        "on_chain: {:?}, gas_price: {:?}",
        database.on_chain().latest_height(),
        database.gas_price().latest_height()
    );
    let temp_dir = driver.kill().await;

    // When
    let recovered_driver = FuelCoreDriver::spawn_with_directory(
        temp_dir,
        &[
            "--debug",
            "--poa-instant",
            "true",
            "--state-rewind-duration",
            "7d",
        ],
    )
    .await?;

    // Then
    let recovered_database = &recovered_driver.node.shared.database;
    assert_eq!(
        recovered_database.on_chain().latest_height(),
        Some(BlockHeight::new(height))
    );
    assert_eq!(
        recovered_database.gas_price().latest_height(),
        Some(BlockHeight::new(height))
    );

    recovered_driver.kill().await;
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10))]
    #[test]
    fn gas_price_updater__can_recover_on_startup_when_gas_price_db_is_behind((height, lower_height) in height_and_lower_height()) {
        let rt = multithreaded_runtime();
        rt.block_on(
            _gas_price_updater__can_recover_on_startup_when_gas_price_db_is_behind(height, lower_height)
        ).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn gas_price_updater__if_no_metadata_history_start_from_current_block()
-> anyhow::Result<()> {
    let driver = FuelCoreDriver::spawn(&[
        "--debug",
        "--poa-instant",
        "true",
        "--state-rewind-duration",
        "7d",
    ])
    .await?;

    // Given
    let height = 100;
    let lower_height = 0;
    driver.client.produce_blocks(height, None).await?;
    let database = &driver.node.shared.database;
    assert_eq!(
        database.on_chain().latest_height(),
        Some(BlockHeight::new(height))
    );

    let diff = height - lower_height;
    for _ in 0..diff {
        let _ = database.gas_price().rollback_last_block();
    }
    assert!(database.on_chain().latest_height() > database.gas_price().latest_height());
    let temp_dir = driver.kill().await;

    // When
    let recovered_driver = FuelCoreDriver::spawn_with_directory(
        temp_dir,
        &[
            "--debug",
            "--poa-instant",
            "true",
            "--state-rewind-duration",
            "7d",
        ],
    )
    .await?;

    // Then
    // advance the block height to the next block to add the metadata to db
    recovered_driver.client.produce_blocks(1, None).await?;
    // And wait for the gas price updater to update the gas price metadata.
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;

    let recovered_database = &recovered_driver.node.shared.database;
    let next_height = height + 1;
    assert_eq!(
        recovered_database.on_chain().latest_height(),
        Some(BlockHeight::new(next_height))
    );
    assert_eq!(
        recovered_database.gas_price().latest_height(),
        Some(BlockHeight::new(next_height))
    );

    recovered_driver.kill().await;
    Ok(())
}

fn multithreaded_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
}
