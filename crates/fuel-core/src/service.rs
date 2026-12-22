use std::{
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};

use adapters::{
    TxStatusManagerAdapter,
    ready_signal::ReadySignal,
};
pub use config::{
    Config,
    DbType,
    RelayerConsensusConfig,
};
use fuel_core_chain_config::{
    ConsensusConfig,
    GenesisCommitment,
};
use fuel_core_poa::{
    ports::BlockImporter,
    verifier::verify_consensus,
};
pub use fuel_core_services::Service as ServiceTrait;
use fuel_core_services::{
    RunnableService,
    RunnableTask,
    ServiceRunner,
    State,
    StateWatcher,
    TaskNextAction,
};
use fuel_core_storage::{
    IsNotFound,
    StorageAsMut,
    not_found,
    tables::SealedBlockConsensus,
    transactional::{
        AtomicView,
        ReadTransaction,
        StorageChanges,
    },
};
use fuel_core_types::{
    blockchain::consensus::Consensus,
    fuel_types::BlockHeight,
};

use self::adapters::BlockImporterAdapter;
use crate::{
    combined_database::{
        CombinedDatabase,
        ShutdownListener,
    },
    database::Database,
    service::{
        adapters::{
            ExecutorAdapter,
            PoAAdapter,
        },
        sub_services::TxPoolSharedState,
    },
};

#[cfg(feature = "rpc")]
use crate::database::database_description::block_aggregator::BlockAggregatorDatabase;
#[cfg(feature = "rpc")]
use fuel_core_block_aggregator_api::db::storage_or_remote_db::StorageOrRemoteBlocksProvider;

pub mod adapters;
pub mod config;
pub mod fee_assets;
pub mod genesis;
pub mod metrics;
mod query;
pub mod sub_services;
pub mod vm_pool;

#[derive(Clone)]
pub struct SharedState {
    /// The PoA adaptor around the shared state of the consensus module.
    pub poa_adapter: PoAAdapter,
    /// The transaction pool shared state.
    pub txpool_shared_state: TxPoolSharedState,
    /// The Tx Status Manager
    pub tx_status_manager: TxStatusManagerAdapter,
    /// The P2P network shared state.
    #[cfg(feature = "p2p")]
    pub network: Option<fuel_core_p2p::service::SharedState>,
    #[cfg(feature = "relayer")]
    /// The Relayer shared state.
    pub relayer: Option<fuel_core_relayer::SharedState>,
    /// The GraphQL shared state.
    pub graph_ql: crate::fuel_core_graphql_api::api_service::SharedState,
    /// The underlying database.
    pub database: CombinedDatabase,
    /// Subscribe to new block production.
    pub block_importer: BlockImporterAdapter,
    /// The executor to validate blocks.
    pub executor: ExecutorAdapter,
    /// The config of the service.
    pub config: Config,
    /// The compression service shared data.
    pub compression: Option<fuel_core_compression_service::service::SharedData>,
    /// The gas price service shared data.
    pub gas_price_service: fuel_core_gas_price_service::v1::service::SharedData,
    #[cfg(feature = "rpc")]
    /// The block aggregator RPC shared data.
    pub block_aggregator_rpc: Option<
        fuel_core_block_aggregator_api::service::SharedState<
            StorageOrRemoteBlocksProvider<Database<BlockAggregatorDatabase>>,
        >,
    >,
}

pub struct FuelService {
    /// The `ServiceRunner` used for `FuelService`.
    ///
    /// # Dev-note: The `FuelService` is already exposed as a public API and used by many crates.
    /// To provide a user-friendly API and avoid breaking many downstream crates, `ServiceRunner`
    /// is wrapped inside.
    runner: ServiceRunner<Task>,
    /// The shared state of the service
    pub sub_services: Arc<SubServices>,
    /// The shared state of the service
    pub shared: SharedState,
    /// The address bound by the system for serving the API
    pub bound_address: SocketAddr,
    /// RPC address
    #[cfg(feature = "rpc")]
    pub rpc_address: Option<SocketAddr>,
}

impl Drop for FuelService {
    fn drop(&mut self) {
        self.send_stop_signal();
    }
}

impl FuelService {
    /// Creates a `FuelService` instance from service config
    #[tracing::instrument(skip_all, fields(name = %config.name))]
    pub fn new<Shutdown>(
        mut database: CombinedDatabase,
        config: Config,
        shutdown_listener: &mut Shutdown,
    ) -> anyhow::Result<Self>
    where
        Shutdown: ShutdownListener,
    {
        let config = config.make_config_consistent();

        // initialize state
        tracing::info!("Initializing database");
        database.check_version()?;

        Self::make_database_compatible_with_config(
            &mut database,
            &config,
            shutdown_listener,
        )?;

        // initialize sub services
        database.sync_aux_db_heights(shutdown_listener)?;

        let block_production_ready_signal = ReadySignal::new();
        let off_chain_indexer_ready = ReadySignal::new();

        let (services, shared) = sub_services::init_sub_services(
            &config,
            database.clone(),
            block_production_ready_signal.clone(),
            off_chain_indexer_ready.clone(),
        )?;

        let sub_services = Arc::new(services);
        let task = Task::new(sub_services.clone(), database, shared.clone())?;
        let runner = ServiceRunner::new_with_params(
            task,
            TaskParams {
                block_production_ready_signal,
            },
        );
        let bound_address = runner.shared.graph_ql.bound_address;

        #[cfg(feature = "rpc")]
        let rpc_address = runner
            .shared
            .block_aggregator_rpc
            .clone()
            .map(|state| state.bound_address);

        Ok(FuelService {
            sub_services,
            bound_address,
            shared,
            runner,
            #[cfg(feature = "rpc")]
            rpc_address,
        })
    }

    /// Creates and starts fuel node instance from service config
    pub async fn new_node(config: Config) -> anyhow::Result<Self> {
        // initialize database
        let combined_database =
            CombinedDatabase::from_config(&config.combined_db_config)?;

        Self::from_combined_database(combined_database, config).await
    }

    /// Creates and starts fuel node instance from service config and a pre-existing on-chain database
    pub async fn from_database(
        database: Database,
        config: Config,
    ) -> anyhow::Result<Self> {
        let combined_database = CombinedDatabase::new(
            database,
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            #[cfg(feature = "rpc")]
            Default::default(),
        );
        Self::from_combined_database(combined_database, config).await
    }

    /// Creates and starts fuel node instance from service config and a pre-existing combined database
    pub async fn from_combined_database(
        combined_database: CombinedDatabase,
        config: Config,
    ) -> anyhow::Result<Self> {
        let mut listener = crate::ShutdownListener::spawn();
        let service = Self::new(combined_database, config, &mut listener)?;
        let state = service.start_and_await().await?;

        if !state.started() {
            return Err(anyhow::anyhow!(
                "The state of the service is not started: {state:?}"
            ));
        }
        Ok(service)
    }

    #[cfg(feature = "relayer")]
    /// Wait for the Relayer to be in sync with
    /// the data availability layer.
    ///
    /// Yields until the relayer reaches a point where it
    /// considered up to date. Note that there's no guarantee
    /// the relayer will ever catch up to the da layer and
    /// may fall behind immediately after this future completes.
    ///
    /// The only guarantee is that if this future completes then
    /// the relayer did reach consistency with the da layer for
    /// some period of time.
    pub async fn await_relayer_synced(&self) -> anyhow::Result<()> {
        if let Some(relayer_handle) = &self.runner.shared.relayer {
            relayer_handle.await_synced().await?;
        }
        Ok(())
    }

    /// Waits until the compression service has synced
    /// with the given block height
    pub async fn await_compression_synced_until(
        &self,
        block_height: &BlockHeight,
    ) -> anyhow::Result<()> {
        if let Some(sync_observer) = &self.runner.shared.compression {
            sync_observer.await_synced_until(block_height).await?;
        }
        Ok(())
    }

    /// Waits until the gas price service has synced
    /// with current l2 block height
    pub async fn await_gas_price_synced(&self) -> anyhow::Result<()> {
        let _ = &self.runner.shared.gas_price_service.await_synced().await?;
        Ok(())
    }

    fn make_database_compatible_with_config<Shutdown>(
        combined_database: &mut CombinedDatabase,
        config: &Config,
        shutdown_listener: &mut Shutdown,
    ) -> anyhow::Result<()>
    where
        Shutdown: ShutdownListener,
    {
        let start_up_consensus_config = &config.snapshot_reader.chain_config().consensus;

        let mut found_override_height = None;
        match start_up_consensus_config {
            ConsensusConfig::PoA { .. } => {
                // We don't support overriding of the heights for PoA version 1.
            }
            ConsensusConfig::PoAV2(poa) => {
                let on_chain_view = combined_database.on_chain().latest_view()?;

                for override_height in poa.get_all_overrides().keys() {
                    let Some(current_height) = on_chain_view.maybe_latest_height()?
                    else {
                        // Database is empty, nothing to rollback
                        return Ok(());
                    };

                    if override_height > &current_height {
                        return Ok(());
                    }

                    let block_header = on_chain_view
                        .get_sealed_block_header(override_height)?
                        .ok_or(not_found!("SealedBlockHeader"))?;
                    let header = block_header.entity;
                    let seal = block_header.consensus;

                    if let Consensus::PoA(poa_seal) = seal {
                        let block_valid = verify_consensus(
                            start_up_consensus_config,
                            &header,
                            &poa_seal,
                        );

                        if !block_valid {
                            found_override_height = Some(override_height);
                        }
                    } else {
                        return Err(anyhow::anyhow!(
                            "The consensus at override height {override_height} is not PoA."
                        ));
                    };
                }
            }
        }

        if let Some(override_height) = found_override_height {
            let rollback_height = override_height.pred().ok_or(anyhow::anyhow!(
                "The override height is zero. \
                The override height should be greater than zero."
            ))?;
            tracing::warn!(
                "The consensus at override height {override_height} \
                does not match with the database. \
                Rollbacking the database to the height {rollback_height}"
            );
            combined_database.rollback_to(rollback_height, shutdown_listener)?;
        }

        Ok(())
    }

    fn override_chain_config_if_needed(&self) -> anyhow::Result<()> {
        let chain_config = self.shared.config.snapshot_reader.chain_config();
        let on_chain_view = self.shared.database.on_chain().latest_view()?;
        let chain_config_hash = chain_config.root()?.into();
        let mut initialized_genesis = on_chain_view.get_genesis()?;
        let genesis_chain_config_hash = initialized_genesis.chain_config_hash;

        if genesis_chain_config_hash != chain_config_hash {
            tracing::warn!(
                "The genesis chain config hash({genesis_chain_config_hash}) \
                is different from the current one({chain_config_hash}). \
                Updating the genesis consensus parameters."
            );

            let genesis_block_height =
                on_chain_view.genesis_height()?.ok_or(anyhow::anyhow!(
                    "The genesis block height is not found in the database \
                    during overriding the chain config hash."
                ))?;
            let mut database_tx = on_chain_view.read_transaction();

            initialized_genesis.chain_config_hash = chain_config_hash;
            database_tx
                .storage_as_mut::<SealedBlockConsensus>()
                .insert(
                    &genesis_block_height,
                    &Consensus::Genesis(initialized_genesis),
                )?;

            self.shared.database.on_chain().data.commit_changes(
                Some(genesis_block_height),
                StorageChanges::Changes(database_tx.into_changes()),
            )?;
        }

        Ok(())
    }

    async fn prepare_genesis(&self, watcher: &StateWatcher) -> anyhow::Result<()> {
        // check if chain is initialized
        if let Err(err) = self.shared.database.on_chain().latest_view()?.get_genesis()
            && err.is_not_found()
        {
            let result = genesis::execute_genesis_block(
                watcher.clone(),
                &self.shared.config,
                &self.shared.database,
            )
            .await?;

            self.shared.block_importer.commit_result(result).await?;
        }

        // repopulate missing tables
        genesis::recover_missing_tables_from_genesis_state_config(
            watcher.clone(),
            &self.shared.config,
            &self.shared.database,
        )
        .await?;

        self.override_chain_config_if_needed()
    }
}

impl FuelService {
    /// Start all sub services and await for them to start.
    pub async fn start_and_await(&self) -> anyhow::Result<State> {
        let watcher = self.runner.state_watcher();
        self.prepare_genesis(&watcher).await?;
        self.runner.start_and_await().await
    }

    /// Sends the stop signal to all sub services.
    pub fn send_stop_signal(&self) -> bool {
        self.runner.stop()
    }

    /// Awaits for all services to shutdown.
    pub async fn await_shutdown(&self) -> anyhow::Result<State> {
        self.runner.await_stop().await
    }

    /// Sends the stop signal to all sub services and awaits for all services to shutdown.
    pub async fn send_stop_signal_and_await_shutdown(&self) -> anyhow::Result<State> {
        self.runner.stop_and_await().await
    }

    pub fn state(&self) -> State {
        self.runner.state()
    }

    pub fn sub_services(&self) -> &SubServices {
        self.sub_services.as_ref()
    }
}

pub type SubServices = Vec<Box<dyn ServiceTrait + Send + Sync + 'static>>;

struct Task {
    /// The list of started sub services.
    services: Arc<SubServices>,
    /// The copies of the databases used by services.
    database: CombinedDatabase,
    /// The address bound by the system for serving the API
    pub shared: SharedState,
}

impl Task {
    /// Private inner method for initializing the fuel service task
    pub fn new(
        services: Arc<SubServices>,
        database: CombinedDatabase,
        shared: SharedState,
    ) -> anyhow::Result<Task> {
        Ok(Task {
            services,
            database,
            shared,
        })
    }
}

#[derive(Default)]
struct TaskParams {
    block_production_ready_signal: ReadySignal,
}

#[async_trait::async_trait]
impl RunnableService for Task {
    const NAME: &'static str = "FuelService";
    type SharedData = SharedState;
    type Task = Task;
    type TaskParams = TaskParams;

    fn shared_data(&self) -> Self::SharedData {
        self.shared.clone()
    }

    async fn into_task(
        mut self,
        watcher: &StateWatcher,
        params: Self::TaskParams,
    ) -> anyhow::Result<Self::Task> {
        let mut watcher = watcher.clone();

        for service in self.services.iter() {
            tokio::select! {
                _ = watcher.wait_stopping_or_stopped() => {
                    break;
                }
                result = service.start_and_await() => {
                    result?;
                }
            }
        }

        params.block_production_ready_signal.send_ready_signal();

        Ok(self)
    }
}

impl RunnableTask for Task {
    #[tracing::instrument(skip_all)]
    async fn run(&mut self, watcher: &mut StateWatcher) -> TaskNextAction {
        let mut stop_signals = vec![];
        for service in self.services.iter() {
            stop_signals.push(service.await_stop())
        }
        stop_signals.push(Box::pin(watcher.while_started()));

        let (result, _, _) = futures::future::select_all(stop_signals).await;

        if let Err(err) = result {
            tracing::error!("Got an error during listen for shutdown: {}", err);
        }

        // We received the stop signal from any of one source, so stop this service and
        // all sub-services.
        TaskNextAction::Stop
    }

    async fn shutdown(self) -> anyhow::Result<()> {
        // Redis-locked authorities are the HA leaders from the shutdown stall:
        // keep P2P up long enough to heartbeat the final height and serve the
        // block. Nodes without a leader lock only yield so the height update
        // is applied; they must not pay this wait in tests.
        let gossip_flush = self
            .shared
            .config
            .leader_lock
            .is_some()
            .then_some(LEADER_SHUTDOWN_GOSSIP_FLUSH);
        // A commit that waits for a subscriber must not go through once the
        // subscribers start to stop.
        self.shared
            .block_importer
            .block_importer
            .stop_pending_commits();
        shutdown_sub_services(self.services.as_ref(), gossip_flush).await;

        self.database.shutdown();
        Ok(())
    }
}

/// After PoA stops, a locked leader keeps P2P alive this long so peers can
/// observe the final heartbeat (`--heartbeat-idle-duration`, default 100ms)
/// and pull the block. Well inside a typical termination grace period.
const LEADER_SHUTDOWN_GOSSIP_FLUSH: Duration = Duration::from_secs(2);

const POA_SERVICE_NAME: &str = "PoA";
const P2P_SERVICE_NAME: &str = "P2P";

/// Stop PoA before P2P.
///
/// Parallel shutdown lets P2P exit while PoA is still committing. The block
/// is then on disk and in the leader-lock stream, but peers never see the
/// height. Awaiting PoA first finishes any in-flight production (the importer
/// broadcast fires during commit). P2P stays up through `gossip_flush` when
/// the node holds a leader lock, then stops. Remaining services stop together.
async fn shutdown_sub_services(services: &SubServices, gossip_flush: Option<Duration>) {
    let total_services = services.len();
    let (poa, rest): (Vec<_>, Vec<_>) = services
        .iter()
        .partition(|service| service.name() == POA_SERVICE_NAME);
    let (p2p, rest): (Vec<_>, Vec<_>) = rest
        .into_iter()
        .partition(|service| service.name() == P2P_SERVICE_NAME);

    let mut next_num = 1usize;
    for service in &poa {
        stop_sub_service(next_num, total_services, service.as_ref()).await;
        next_num = next_num.saturating_add(1);
    }

    if !poa.is_empty() && !p2p.is_empty() {
        if let Some(flush) = gossip_flush {
            tracing::info!(
                ?flush,
                "PoA stopped; flushing final block gossip before stopping P2P"
            );
            tokio::time::sleep(flush).await;
        } else {
            tokio::task::yield_now().await;
        }
    }

    for service in &p2p {
        stop_sub_service(next_num, total_services, service.as_ref()).await;
        next_num = next_num.saturating_add(1);
    }

    let mut rest_stops = Vec::with_capacity(rest.len());
    for service in &rest {
        rest_stops.push(stop_sub_service(next_num, total_services, service.as_ref()));
        next_num = next_num.saturating_add(1);
    }
    futures::future::join_all(rest_stops).await;
}

async fn stop_sub_service(
    service_num: usize,
    total_services: usize,
    service: &(dyn ServiceTrait + Send + Sync + 'static),
) {
    tracing::info!(
        service_num,
        total_services,
        state_before = ?service.state(),
        "FuelService about to stop sub-service"
    );
    let result = service.stop_and_await().await;

    tracing::info!(
        service_num,
        total_services,
        result = ?result,
        state_after = ?service.state(),
        "FuelService finished waiting for sub-service shutdown"
    );

    if let Err(err) = result {
        tracing::error!(
            "Got an error during awaiting for stop of the service: {}",
            err
        );
    }
}

#[allow(non_snake_case)]
#[cfg(test)]
mod tests {
    use crate::{
        ShutdownListener,
        service::{
            Config,
            FuelService,
        },
    };
    use fuel_core_services::State;
    use std::{
        thread::sleep,
        time::Duration,
    };

    #[tokio::test]
    async fn stop_sub_service_shutdown_all_services() {
        // The test verify that if we stop any of sub-services
        let mut i = 0;
        loop {
            let mut shutdown = ShutdownListener::spawn();
            #[cfg(not(feature = "rpc"))]
            let config = Config::local_node();
            #[cfg(feature = "rpc")]
            let config = Config::local_node_with_rpc();
            let service =
                FuelService::new(Default::default(), config, &mut shutdown).unwrap();
            service.start_and_await().await.unwrap();
            sleep(Duration::from_secs(1));
            for service in service.sub_services() {
                assert_eq!(service.state(), State::Started);
            }

            if i < service.sub_services().len() {
                service.sub_services()[i].stop_and_await().await.unwrap();
                tokio::time::timeout(Duration::from_secs(5), service.await_shutdown())
                    .await
                    .expect("Failed to stop the service in reasonable period of time")
                    .expect("Failed to stop the service");
            } else {
                break;
            }
            i += 1;
        }

        // Current services:
        // -    tx status manager
        // -    graphql
        // -    graphql worker
        // -    txpool
        // -    PoA
        // -    gas price service
        // -    chain info provider
        #[allow(unused_mut)]
        #[cfg(not(feature = "rpc"))]
        let mut expected_services = 7;
        #[cfg(feature = "rpc")]
        let mut expected_services = 8;

        // Relayer service is disabled with `Config::local_node`.
        // #[cfg(feature = "relayer")]
        // {
        //     expected_services += 1;
        // }
        #[cfg(feature = "p2p")]
        {
            // p2p & sync & preconfirmation signature service
            expected_services += 3;
        }
        #[cfg(feature = "shared-sequencer")]
        {
            expected_services += 1;
        }

        // # Dev-note: Update the `expected_services` when we add/remove a new/old service.
        assert_eq!(i, expected_services);
    }

    #[tokio::test]
    async fn stop_and_await___stops_all_services() {
        let mut shutdown = ShutdownListener::spawn();
        let service =
            FuelService::new(Default::default(), Config::local_node(), &mut shutdown)
                .unwrap();
        service.start_and_await().await.unwrap();
        let sub_services_watchers: Vec<_> = service
            .sub_services()
            .iter()
            .map(|s| s.state_watcher())
            .collect();

        sleep(Duration::from_secs(1));
        for service in service.sub_services() {
            assert_eq!(service.state(), State::Started);
        }
        service.send_stop_signal_and_await_shutdown().await.unwrap();

        for mut service in sub_services_watchers {
            // Check that the state is `Stopped`(not `StoppedWithError`)
            assert_eq!(service.borrow_and_update().clone(), State::Stopped);
        }
    }

    struct RecordingService {
        name: &'static str,
        order: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    #[async_trait::async_trait]
    impl super::ServiceTrait for RecordingService {
        fn start(&self) -> anyhow::Result<()> {
            Ok(())
        }

        async fn start_and_await(&self) -> anyhow::Result<State> {
            Ok(State::Started)
        }

        async fn await_start_or_stop(&self) -> anyhow::Result<State> {
            Ok(State::Started)
        }

        fn stop(&self) -> bool {
            true
        }

        async fn stop_and_await(&self) -> anyhow::Result<State> {
            self.order.lock().expect("order lock").push(self.name);
            Ok(State::Stopped)
        }

        async fn await_stop(&self) -> anyhow::Result<State> {
            Ok(State::Stopped)
        }

        fn state(&self) -> State {
            State::Started
        }

        fn state_watcher(&self) -> fuel_core_services::StateWatcher {
            fuel_core_services::StateWatcher::started()
        }

        fn name(&self) -> &'static str {
            self.name
        }
    }

    fn recording(
        name: &'static str,
        order: &std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    ) -> Box<dyn super::ServiceTrait + Send + Sync> {
        Box::new(RecordingService {
            name,
            order: order.clone(),
        })
    }

    #[tokio::test]
    async fn shutdown_stops_poa_then_p2p_before_the_rest() {
        let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let services: super::SubServices = vec![
            recording("GasPriceServiceV1", &order),
            recording("P2P", &order),
            recording("TxPool", &order),
            recording("PoA", &order),
        ];

        let started = std::time::Instant::now();
        super::shutdown_sub_services(&services, None).await;
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "nodes without a leader lock must not wait out the gossip flush"
        );
        let stopped = order.lock().expect("order lock").clone();
        assert_eq!(&stopped[..2], ["PoA", "P2P"]);
        let mut rest = stopped[2..].to_vec();
        rest.sort_unstable();
        assert_eq!(rest, ["GasPriceServiceV1", "TxPool"]);
    }

    #[tokio::test]
    async fn shutdown_flushes_gossip_between_poa_and_p2p_when_asked() {
        let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let services: super::SubServices = vec![
            recording("P2P", &order),
            recording("PoA", &order),
            recording("TxPool", &order),
        ];
        let flush = Duration::from_millis(200);

        let started = std::time::Instant::now();
        super::shutdown_sub_services(&services, Some(flush)).await;

        assert!(started.elapsed() >= flush);
        assert_eq!(
            order.lock().expect("order lock").as_slice(),
            ["PoA", "P2P", "TxPool"]
        );
    }
}
