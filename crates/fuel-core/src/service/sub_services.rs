#![allow(clippy::let_unit_value)]
use fuel_core_storage::iter::IteratorOverTable;

use super::{
    DbType,
    adapters::{
        FuelBlockSigner,
        P2PAdapter,
        TxStatusManagerAdapter,
        compression_adapters::{
            CompressionBlockDBAdapter,
            CompressionServiceAdapter,
        },
    },
    config::DaCompressionMode,
    genesis::create_genesis_block,
};
#[cfg(feature = "rpc")]
use crate::database::database_description::on_chain::OnChain;
#[cfg(feature = "relayer")]
use crate::relayer::Config as RelayerConfig;
#[cfg(feature = "p2p")]
use crate::service::adapters::consensus_module::poa::pre_confirmation_signature::{
    key_generator::Ed25519KeyGenerator,
    trigger::TimeBasedTrigger,
    tx_receiver::PreconfirmationsReceiver,
};
use crate::{
    combined_database::CombinedDatabase,
    database::Database,
    fuel_core_graphql_api::{
        self,
        Config as GraphQLConfig,
    },
    graphql_api::worker_service::{
        self,
    },
    schema::build_schema,
    service::{
        Config,
        SharedState,
        SubServices,
        adapters::{
            BlockImporterAdapter,
            BlockProducerAdapter,
            ChainStateInfoProvider,
            ExecutorAdapter,
            MaybeRelayerAdapter,
            PoAAdapter,
            PreconfirmationSender,
            SharedMemoryPool,
            SystemTime,
            TxPoolAdapter,
            UniversalGasPriceProvider,
            VerifierAdapter,
            chain_state_info_provider,
            consensus_module::poa::{
                InDirectoryPredefinedBlocks,
                NoopReconciliationAdapter,
                ReconciliationAdapter,
                RedisLeaderLeaseAdapter,
            },
            fuel_gas_price_provider::FuelGasPriceProvider,
            graphql_api::GraphQLBlockImporter,
            import_result_provider::ImportResultProvider,
            ready_signal::{
                Readiness,
                ReadySignal,
            },
            tx_status_manager::ConsensusConfigProtocolPublicKey,
        },
    },
};
use fuel_core_compression_service::service::new_service as new_compression_service;
use fuel_core_gas_price_service::v1::{
    algorithm::AlgorithmV1,
    da_source_service::block_committer_costs::{
        BlockCommitterDaBlockCosts,
        BlockCommitterHttpApi,
    },
    metadata::V1AlgorithmConfig,
    service::SharedData,
    uninitialized_task::new_gas_price_service_v1,
};
use fuel_core_poa::Trigger;
use fuel_core_storage::{
    self,
    transactional::AtomicView,
};
#[cfg(feature = "relayer")]
use fuel_core_types::blockchain::primitives::DaBlockHeight;
use fuel_core_types::signer::SignMode;
#[cfg(feature = "rpc")]
use rpc::*;
use std::sync::Arc;
use tokio::sync::Mutex;

#[cfg(feature = "rpc")]
mod rpc {
    pub use crate::{
        database::database_description::block_aggregator::BlockAggregatorDatabase,
        service::adapters::rpc::ReceiptSource,
    };
    pub use fuel_core_block_aggregator_api::{
        blocks::old_block_source::{
            OldBlocksSource,
            convertor_adapter::ProtobufBlockConverter,
        },
        service::UninitializedTask,
    };
    pub use fuel_core_services::ServiceRunner;
    pub use fuel_core_types::fuel_types::BlockHeight;
}

pub type PoAService = fuel_core_poa::Service<
    BlockProducerAdapter,
    BlockImporterAdapter,
    SignMode,
    InDirectoryPredefinedBlocks,
    SystemTime,
    ReadySignal,
    ReconciliationAdapter,
>;
#[cfg(feature = "p2p")]
pub type P2PService = fuel_core_p2p::service::Service<Database, TxPoolAdapter>;
pub type TxPoolSharedState = fuel_core_txpool::SharedState;
pub type BlockProducerService = fuel_core_producer::block_producer::Producer<
    Database,
    TxPoolAdapter,
    ExecutorAdapter,
    FuelGasPriceProvider<AlgorithmV1, u32, u64>,
    ChainStateInfoProvider,
>;
pub type GraphQL = fuel_core_graphql_api::api_service::Service;

// TODO: Add to consensus params https://github.com/FuelLabs/fuel-vm/issues/888
pub const DEFAULT_GAS_PRICE_CHANGE_PERCENT: u16 = 10;

pub fn init_sub_services(
    config: &Config,
    database: CombinedDatabase,
    block_production_ready_signal: ReadySignal,
    off_chain_indexer_ready: ReadySignal,
) -> anyhow::Result<(SubServices, SharedState)> {
    let chain_config = config.snapshot_reader.chain_config();
    anyhow::ensure!(
        !config
            .block_producer
            .fee_asset_rates
            .contains_key(chain_config.consensus_parameters.base_asset_id()),
        "The base asset already has its own gas price"
    );
    let chain_id = chain_config.consensus_parameters.chain_id();
    let chain_name = chain_config.chain_name.clone();
    let on_chain_view = database.on_chain().latest_view()?;
    let (new_txs_updater, new_txs_watcher) = tokio::sync::watch::channel(());
    #[cfg(feature = "p2p")]
    let (preconfirmation_sender, preconfirmation_receiver) =
        tokio::sync::mpsc::channel(1024);
    #[cfg(not(feature = "p2p"))]
    let (preconfirmation_sender, _) = tokio::sync::mpsc::channel(1024);

    let genesis_block = on_chain_view
        .genesis_block()?
        .unwrap_or(create_genesis_block(config).compress(&chain_id));
    let last_block_header = on_chain_view
        .get_current_block()?
        .map(|block| block.header().clone())
        .unwrap_or(genesis_block.header().clone());

    let last_height = *last_block_header.height();

    if config.historical_execution
        && config.combined_db_config.database_type != DbType::RocksDb
    {
        return Err(anyhow::anyhow!(
            "Historical execution is only supported with RocksDB"
        ));
    }

    #[cfg(feature = "p2p")]
    let p2p_externals = config
        .p2p
        .clone()
        .map(fuel_core_p2p::service::build_shared_state);

    #[cfg(feature = "p2p")]
    let p2p_adapter = {
        use crate::service::adapters::PeerReportConfig;

        // Hardcoded for now, but left here to be configurable in the future.
        // TODO: https://github.com/FuelLabs/fuel-core/issues/1340
        let peer_report_config = PeerReportConfig {
            successful_block_import: 5.,
            missing_block_headers: -100.,
            bad_block_header: -100.,
            missing_transactions: -100.,
            invalid_transactions: -100.,
        };
        P2PAdapter::new(
            p2p_externals.as_ref().map(|ext| ext.0.clone()),
            peer_report_config,
        )
    };

    #[cfg(not(feature = "p2p"))]
    let p2p_adapter = P2PAdapter::new();

    let protocol_pubkey =
        ConsensusConfigProtocolPublicKey::new(chain_config.consensus.clone());

    let tx_status_manager = fuel_core_tx_status_manager::new_service(
        p2p_adapter.clone(),
        config.tx_status_manager.clone(),
        protocol_pubkey,
    );
    let tx_status_manager_adapter =
        TxStatusManagerAdapter::new(tx_status_manager.shared.clone());
    let preconfirmation_sender = PreconfirmationSender::new(
        preconfirmation_sender,
        tx_status_manager_adapter.clone(),
    );

    let upgradable_executor_config = fuel_core_upgradable_executor::config::Config {
        forbid_fake_coins_default: config.utxo_validation,
        allow_syscall: config.allow_syscall,
        native_executor_version: config.native_executor_version,
        allow_historical_execution: config.historical_execution,
    };
    let executor = ExecutorAdapter::new(
        database.on_chain().clone(),
        database.relayer().clone(),
        upgradable_executor_config,
        new_txs_watcher,
        preconfirmation_sender.clone(),
    );
    let import_result_provider =
        ImportResultProvider::new(database.on_chain().clone(), executor.clone());

    let verifier = VerifierAdapter::new(
        &genesis_block,
        chain_config.consensus.clone(),
        database.on_chain().clone(),
    );

    let mut redis_reconciliation_adapter = config
        .leader_lock
        .as_ref()
        .map(|leader_lock| {
            RedisLeaderLeaseAdapter::new(
                leader_lock.redis_urls.clone(),
                leader_lock.lease_key.clone(),
                leader_lock.lease_ttl,
                leader_lock.node_timeout,
                leader_lock.retry_delay,
                leader_lock.max_retry_delay_offset,
                leader_lock.max_attempts,
                leader_lock.stream_max_len,
            )
            .map(|adapter| {
                adapter
                    .with_quorum_disruption_budget(leader_lock.quorum_disruption_budget)
                    .with_off_chain_indexer_ready(off_chain_indexer_ready.clone())
            })
        })
        .transpose()?;

    let poa_config: fuel_core_poa::Config = config.into();
    let mut production_enabled = !matches!(poa_config.trigger, Trigger::Never);

    if !production_enabled
        && config.debug
        && !matches!(poa_config.signer, SignMode::Unavailable)
    {
        production_enabled = true;
        tracing::info!("Enabled manual block production because of `debug` flag");
    }

    let base = *chain_config.consensus_parameters.base_asset_id();
    if let Some(feed) = &config.fee_asset_feed {
        feed.validate(&base)?;
        anyhow::ensure!(
            !feed
                .assets
                .keys()
                .any(|asset| config.block_producer.fee_asset_rates.contains_key(asset)),
            "Choose one rate source per fee asset"
        );
    }
    let observed = database
        .off_chain()
        .latest_view()?
        .iter_all::<crate::graphql_api::storage::assets::FeeAssetObservations>(None)
        .collect::<fuel_core_storage::Result<_>>()?;
    let fee_asset_rates = super::fee_assets::FeeAssetRates::new(
        production_enabled,
        &config.block_producer.fee_asset_rates,
        config.fee_asset_feed.as_ref(),
        observed,
    );
    let importer_adapter = BlockImporterAdapter::new(
        fee_asset_rates.clone(),
        chain_id,
        config.block_importer.clone(),
        database.on_chain().clone(),
        executor.clone(),
        verifier.clone(),
    );

    let chain_state_info_provider_service = chain_state_info_provider::new_service(
        database.on_chain().clone(),
        &importer_adapter,
    );
    let mut chain_state_info_provider =
        ChainStateInfoProvider::new(chain_state_info_provider_service.shared.clone());
    chain_state_info_provider.enable_fee_assets = config.block_producer.enable_fee_assets;

    #[cfg(feature = "relayer")]
    let relayer_service = if let Some(config) = &config.relayer {
        Some(fuel_core_relayer::new_service(
            database.relayer().clone(),
            config.clone(),
        )?)
    } else {
        None
    };

    let relayer_adapter = MaybeRelayerAdapter {
        #[cfg(feature = "relayer")]
        relayer_synced: relayer_service.as_ref().map(|r| r.shared.clone()),
        #[cfg(feature = "relayer")]
        relayer_database: database.relayer().clone(),
        #[cfg(feature = "relayer")]
        da_deploy_height: config.relayer.as_ref().map_or(
            DaBlockHeight(RelayerConfig::DEFAULT_DA_DEPLOY_HEIGHT),
            |config| config.da_deploy_height,
        ),
    };

    let genesis_block_height = *genesis_block.header().height();
    let settings = chain_state_info_provider.clone();
    let block_stream = importer_adapter.events_shared_result();

    let committer_api =
        BlockCommitterHttpApi::new(config.gas_price_config.da_committer_url.clone());
    let da_source = BlockCommitterDaBlockCosts::new(committer_api);
    let v1_config = V1AlgorithmConfig::from(config.clone());

    let gas_price_service_v1 = new_gas_price_service_v1(
        v1_config,
        genesis_block_height,
        settings,
        block_stream,
        database.gas_price().clone(),
        da_source,
        database.on_chain().clone(),
    )?;
    let SharedData {
        gas_price_algo,
        latest_gas_price,
        ..
    } = gas_price_service_v1.shared.clone();
    // The worst-case estimate compounds the *combined* (exec + DA) gas price at a single
    // percentage, so it has to use the larger of the two configured change percentages to
    // remain an upper bound. `--gas-price-change-percent` sets both, and defaults to
    // `DEFAULT_GAS_PRICE_CHANGE_PERCENT`.
    let gas_price_change_percent = config
        .gas_price_config
        .exec_gas_price_change_percent
        .max(config.gas_price_config.max_da_gas_price_change_percent);
    let mut universal_gas_price_provider = UniversalGasPriceProvider::new_from_inner(
        latest_gas_price,
        gas_price_change_percent,
    );

    universal_gas_price_provider.fee_asset_rates = fee_asset_rates.clone();

    let producer_gas_price_provider = FuelGasPriceProvider::new(
        gas_price_algo.clone(),
        universal_gas_price_provider.clone(),
    );

    let txpool = fuel_core_txpool::new_service(
        chain_id,
        config.txpool.clone(),
        p2p_adapter.clone(),
        importer_adapter.clone(),
        database.on_chain().clone(),
        chain_state_info_provider.clone(),
        last_height,
        universal_gas_price_provider.clone(),
        executor.clone(),
        new_txs_updater,
        preconfirmation_sender,
    );
    let tx_pool_adapter = TxPoolAdapter::new(txpool.shared.clone());

    #[cfg(feature = "p2p")]
    let mut network = config.p2p.clone().zip(p2p_externals).map(
        |(p2p_config, (shared_state, request_receiver))| {
            fuel_core_p2p::service::new_service(
                chain_id,
                last_height,
                p2p_config,
                shared_state,
                request_receiver,
                database.on_chain().clone(),
                importer_adapter.clone(),
                tx_pool_adapter.clone(),
            )
        },
    );

    let block_producer = fuel_core_producer::Producer {
        config: config.block_producer.clone(),
        view_provider: database.on_chain().clone(),
        txpool: tx_pool_adapter.clone(),
        executor: Arc::new(executor.clone()),
        relayer: Box::new(relayer_adapter.clone()),
        lock: Mutex::new(()),
        gas_price_provider: producer_gas_price_provider.clone(),
        chain_state_info_provider: chain_state_info_provider.clone(),
    };
    let producer_adapter = BlockProducerAdapter::new(block_producer);

    let signer = FuelBlockSigner::new(config.consensus_signer.clone());

    #[cfg(feature = "shared-sequencer")]
    let shared_sequencer = {
        let config = config.shared_sequencer.clone();

        fuel_core_shared_sequencer::service::new_service(
            importer_adapter.clone(),
            config,
            Arc::new(signer.clone()),
        )?
    };

    let predefined_blocks =
        InDirectoryPredefinedBlocks::new(config.predefined_blocks_path.clone());

    #[cfg(feature = "p2p")]
    let config_preconfirmation: fuel_core_poa::pre_confirmation_signature_service::config::Config =
        config.into();

    #[cfg(feature = "p2p")]
    let pre_confirmation_service = production_enabled
        .then(|| {
            fuel_core_poa::pre_confirmation_signature_service::new_service(
                config_preconfirmation.clone(),
                PreconfirmationsReceiver::new(preconfirmation_receiver),
                p2p_adapter.clone(),
                signer.clone(),
                Ed25519KeyGenerator,
                TimeBasedTrigger::new(
                    SystemTime,
                    config_preconfirmation.key_rotation_interval,
                    config_preconfirmation.key_expiration_interval,
                ),
            )
        })
        .transpose()?;

    let ready_signal_for_graphql = block_production_ready_signal.clone();
    let feed_service = config
        .fee_asset_feed
        .clone()
        .filter(|_| production_enabled && config.block_producer.enable_fee_assets)
        .map(|feed| {
            fuel_core_services::ServiceRunner::new(super::fee_assets::feed::Task::new(
                feed,
                base,
                producer_adapter.clone(),
                fee_asset_rates.clone(),
                config.block_producer.metrics,
            ))
        });
    let poa = production_enabled
        .then(|| -> anyhow::Result<_> {
            let reconciliation_port = redis_reconciliation_adapter
                .take()
                .map(ReconciliationAdapter::Redis)
                .unwrap_or_else(|| {
                    ReconciliationAdapter::Noop(NoopReconciliationAdapter)
                });

            Ok(fuel_core_poa::new_service(
                &last_block_header,
                poa_config,
                tx_pool_adapter.clone(),
                producer_adapter.clone(),
                importer_adapter.clone(),
                p2p_adapter.clone(),
                Arc::new(signer),
                predefined_blocks,
                SystemTime,
                block_production_ready_signal,
                reconciliation_port,
            ))
        })
        .transpose()?;
    let poa_adapter = PoAAdapter::new(poa.as_ref().map(|service| service.shared.clone()));
    let readiness = Readiness::new(
        ready_signal_for_graphql,
        off_chain_indexer_ready.clone(),
        poa.as_ref().map(|service| service.shared.clone()),
    );

    #[cfg(feature = "p2p")]
    let sync = fuel_core_sync::service::new_service(
        last_height,
        p2p_adapter.clone(),
        importer_adapter.clone(),
        super::adapters::ConsensusAdapter::new(
            verifier.clone(),
            config.relayer_consensus_config.clone(),
            relayer_adapter,
        ),
        config.sync,
    )?;

    // we allow the consumers of the database access even
    // when the compression service is disabled
    let compression_service_adapter =
        CompressionServiceAdapter::new(database.compression().clone());

    let compression_importer_adapter = CompressionBlockDBAdapter::new(
        importer_adapter.clone(),
        database.on_chain().clone(),
    );

    let compression_service = match &config.da_compression {
        DaCompressionMode::Disabled => None,
        DaCompressionMode::Enabled(cfg) => Some(
            new_compression_service(
                compression_importer_adapter,
                database.compression().clone(),
                cfg.clone(),
                database.on_chain().clone(),
                chain_id,
            )
            .map_err(|e| anyhow::anyhow!(e))?,
        ),
    };

    let schema = crate::schema::dap::init(build_schema(), config.debug)
        .data(database.on_chain().clone());

    let graphql_block_importer =
        GraphQLBlockImporter::new(importer_adapter.clone(), import_result_provider);
    let graphql_worker_context = worker_service::Context {
        fee_asset_rates: fee_asset_rates.clone(),
        tx_status_manager: tx_status_manager_adapter.clone(),
        block_importer: graphql_block_importer,
        on_chain_database: database.on_chain().clone(),
        off_chain_database: database.off_chain().clone(),
        continue_on_error: config.continue_on_error,
        block_subscriptions_queue: config.graphql_config.block_subscriptions_queue,
        parallel_blocks: config.graphql_config.off_chain_catch_up_parallel_blocks,
        consensus_parameters: &chain_config.consensus_parameters,
        off_chain_indexer_ready,
    };
    let graphql_worker =
        fuel_core_graphql_api::worker_service::new_service(graphql_worker_context)?;

    let graphql_block_height_subscription_handle = graphql_worker.shared.clone();

    if let Some(retention) = config.history_retention {
        let off_chain_view = database.off_chain().latest_view()?;
        let cutoff =
            fuel_core_graphql_api::ports::OffChainDatabase::history_retention_cutoff(
                &off_chain_view,
            )?;
        if cutoff.is_none() {
            tracing::warn!(
                retention_secs = retention.as_secs(),
                "--history-retention is set, but this database has no stored retention cutoff \
                 (never pruned, or pruned by an older image). Missing blocks and transactions \
                 return null instead of a retention error. To persist the actual cutoff, run \
                 `fuel-core archive backup --history-retention <duration> --prune-in-place` \
                 once with the same or a shorter duration than the earlier prune."
            );
        }
    }

    let graphql_config = GraphQLConfig {
        config: config.graphql_config.clone(),
        utxo_validation: config.utxo_validation,
        debug: config.debug,
        historical_execution: config.historical_execution,
        history_retention: config.history_retention,
        allow_syscall: config.allow_syscall,
        expensive_subscriptions: config.expensive_subscriptions,
        max_tx: config.txpool.pool_limits.max_txs,
        max_gas: config.txpool.pool_limits.max_gas,
        max_size: config.txpool.pool_limits.max_bytes_size,
        max_txpool_dependency_chain_length: config.txpool.max_txs_chain_count,
        chain_name,
    };

    #[cfg(feature = "rpc")]
    let block_aggregator_rpc = if let Some(config) = config.rpc_config.as_ref() {
        Some(init_rpc_server(
            config,
            &database,
            &importer_adapter,
            genesis_block_height,
        )?)
    } else {
        None
    };

    let graph_ql = fuel_core_graphql_api::api_service::new_service(
        *genesis_block.header().height(),
        graphql_config,
        schema,
        database.on_chain().clone(),
        database.off_chain().clone(),
        Box::new(tx_pool_adapter),
        Box::new(tx_status_manager_adapter.clone()),
        Box::new(producer_adapter),
        Box::new(poa_adapter.clone()),
        readiness,
        Box::new(p2p_adapter),
        Box::new(universal_gas_price_provider),
        Box::new(chain_state_info_provider),
        SharedMemoryPool::new(config.memory_pool_size),
        graphql_block_height_subscription_handle,
        Box::new(compression_service_adapter),
    )?;

    let shared = SharedState {
        poa_adapter,
        txpool_shared_state: txpool.shared.clone(),
        #[cfg(feature = "p2p")]
        network: network.as_ref().map(|n| n.shared.clone()),
        #[cfg(feature = "relayer")]
        relayer: relayer_service.as_ref().map(|r| r.shared.clone()),
        graph_ql: graph_ql.shared.clone(),
        database,
        block_importer: importer_adapter,
        executor,
        config: config.clone(),
        tx_status_manager: tx_status_manager_adapter,
        compression: compression_service.as_ref().map(|c| c.shared.clone()),
        gas_price_service: gas_price_service_v1.shared.clone(),
        #[cfg(feature = "rpc")]
        block_aggregator_rpc: block_aggregator_rpc.as_ref().map(|s| s.shared.clone()),
    };

    #[allow(unused_mut)]
    // `FuelService` starts subservices sequentially in this order.
    let mut services: SubServices = vec![
        Box::new(gas_price_service_v1),
        Box::new(txpool),
        Box::new(chain_state_info_provider_service),
    ];

    #[cfg(feature = "relayer")]
    if let Some(relayer) = relayer_service {
        services.push(Box::new(relayer));
    }

    #[cfg(feature = "p2p")]
    let sync = {
        if let Some(network) = network.take() {
            services.push(Box::new(network));
            if let Some(pre_confirmation_service) = pre_confirmation_service {
                services.push(Box::new(pre_confirmation_service));
            }
            Some(sync)
        } else {
            None
        }
    };
    #[cfg(feature = "shared-sequencer")]
    services.push(Box::new(shared_sequencer));

    services.push(Box::new(graph_ql));
    services.push(Box::new(graphql_worker));
    if let Some(feed) = feed_service {
        services.push(Box::new(feed));
    }
    services.push(Box::new(tx_status_manager));
    #[cfg(feature = "rpc")]
    if let Some(block_aggregator_rpc) = block_aggregator_rpc {
        services.push(Box::new(block_aggregator_rpc));
    }

    if let Some(compression_service) = compression_service {
        services.push(Box::new(compression_service));
    }

    // PoA consumes imports too. Production remains gated by the ready signal,
    // which FuelService sends only after every subservice has started.
    // The off-chain worker reports started before historical catch-up, so this
    // signal is not blocked on block re-validation.
    if let Some(poa) = poa {
        services.push(Box::new(poa));
    }

    // Sync starts once consumers are running. The off-chain worker drains
    // importer notifications while it catches up, so recovery does not fill
    // the notification buffer.
    #[cfg(feature = "p2p")]
    {
        if let Some(sync) = sync {
            services.push(Box::new(sync));
        }
    }

    Ok((services, shared))
}

#[allow(clippy::type_complexity)]
#[cfg(feature = "rpc")]
fn init_rpc_server(
    config: &fuel_core_block_aggregator_api::service::Config,
    database: &CombinedDatabase,
    importer_adapter: &BlockImporterAdapter,
    genesis_height: BlockHeight,
) -> anyhow::Result<
    ServiceRunner<
        UninitializedTask<
            OldBlocksSource<ProtobufBlockConverter, Database<OnChain>, ReceiptSource>,
            Database<BlockAggregatorDatabase>,
            Database<BlockAggregatorDatabase>,
        >,
    >,
> {
    let receipts = ReceiptSource::new(database.off_chain().clone());
    let serializer = ProtobufBlockConverter;
    let onchain_db = database.on_chain().clone();
    let importer = importer_adapter.events_shared_result();
    fuel_core_block_aggregator_api::service::new_service(
        database.block_aggregation_storage().clone(),
        serializer,
        onchain_db,
        receipts,
        importer,
        config.clone(),
        genesis_height,
    )
}
