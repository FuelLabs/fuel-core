#[cfg(feature = "rocksdb")]
use crate::state::{
    historical_rocksdb::StateRewindPolicy,
    rocks_db::DatabaseConfig,
};

use crate::{
    database::{
        Database,
        GenesisDatabase,
        Result as DatabaseResult,
        database_description::{
            compression::CompressionDatabase,
            gas_price::GasPriceDatabase,
            off_chain::OffChain,
            on_chain::OnChain,
            relayer::Relayer,
        },
    },
    service::DbType,
};

#[cfg(feature = "rpc")]
use crate::database::database_description::block_aggregator::BlockAggregatorDatabase;
#[cfg(feature = "test-helpers")]
use fuel_core_chain_config::{
    StateConfig,
    StateConfigBuilder,
};
#[cfg(feature = "backup")]
use fuel_core_services::TraceErr;
use fuel_core_storage::Result as StorageResult;
#[cfg(feature = "test-helpers")]
use fuel_core_storage::tables::{
    Coins,
    ContractsAssets,
    ContractsLatestUtxo,
    ContractsRawCode,
    ContractsState,
    Messages,
};
use fuel_core_types::{
    blockchain::primitives::DaBlockHeight,
    fuel_types::BlockHeight,
};
use std::path::PathBuf;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CombinedDatabaseConfig {
    pub database_path: PathBuf,
    pub database_type: DbType,
    #[cfg(feature = "rocksdb")]
    pub database_config: DatabaseConfig,
    #[cfg(feature = "rocksdb")]
    pub state_rewind_policy: StateRewindPolicy,
}

/// A database that combines the on-chain, off-chain and relayer databases into one entity.
#[derive(Default, Clone)]
pub struct CombinedDatabase {
    on_chain: Database<OnChain>,
    off_chain: Database<OffChain>,
    relayer: Database<Relayer>,
    gas_price: Database<GasPriceDatabase>,
    compression: Database<CompressionDatabase>,
    #[cfg(feature = "rpc")]
    block_aggregation_storage: Database<BlockAggregatorDatabase>,
}

impl CombinedDatabase {
    pub fn new(
        on_chain: Database<OnChain>,
        off_chain: Database<OffChain>,
        relayer: Database<Relayer>,
        gas_price: Database<GasPriceDatabase>,
        compression: Database<CompressionDatabase>,
        #[cfg(feature = "rpc")] block_aggregation_storage: Database<
            BlockAggregatorDatabase,
        >,
    ) -> Self {
        Self {
            on_chain,
            off_chain,
            relayer,
            gas_price,
            compression,
            #[cfg(feature = "rpc")]
            block_aggregation_storage,
        }
    }

    #[cfg(feature = "rocksdb")]
    pub fn prune(path: &std::path::Path) -> crate::database::Result<()> {
        crate::state::rocks_db::RocksDb::<OnChain>::prune(path)?;
        crate::state::rocks_db::RocksDb::<OffChain>::prune(path)?;
        crate::state::rocks_db::RocksDb::<Relayer>::prune(path)?;
        crate::state::rocks_db::RocksDb::<GasPriceDatabase>::prune(path)?;
        crate::state::rocks_db::RocksDb::<CompressionDatabase>::prune(path)?;
        #[cfg(feature = "rpc")]
        crate::state::rocks_db::RocksDb::<BlockAggregatorDatabase>::prune(path)?;
        Ok(())
    }

    #[cfg(feature = "backup")]
    pub fn backup(
        db_dir: &std::path::Path,
        backup_dir: &std::path::Path,
    ) -> crate::database::Result<()> {
        use tempfile::TempDir;

        let temp_backup_dir = TempDir::new()
            .trace_err("Failed to create temporary backup directory")
            .map_err(|e| anyhow::anyhow!(e))?;

        Self::backup_databases(db_dir, temp_backup_dir.path())?;

        std::fs::rename(temp_backup_dir.path(), backup_dir)
            .trace_err("Failed to move temporary backup directory")
            .map_err(|e| anyhow::anyhow!(e))?;

        Ok(())
    }

    #[cfg(feature = "backup")]
    fn backup_databases(
        db_dir: &std::path::Path,
        temp_dir: &std::path::Path,
    ) -> crate::database::Result<()> {
        crate::state::rocks_db::RocksDb::<OnChain>::backup(db_dir, temp_dir)
            .trace_err("Failed to backup on-chain database")?;

        crate::state::rocks_db::RocksDb::<OffChain>::backup(db_dir, temp_dir)
            .trace_err("Failed to backup off-chain database")?;

        crate::state::rocks_db::RocksDb::<Relayer>::backup(db_dir, temp_dir)
            .trace_err("Failed to backup relayer database")?;

        crate::state::rocks_db::RocksDb::<GasPriceDatabase>::backup(db_dir, temp_dir)
            .trace_err("Failed to backup gas-price database")?;

        crate::state::rocks_db::RocksDb::<CompressionDatabase>::backup(db_dir, temp_dir)
            .trace_err("Failed to backup compression database")?;

        #[cfg(feature = "rpc")]
        crate::state::rocks_db::RocksDb::<BlockAggregatorDatabase>::backup(
            db_dir, temp_dir,
        )
        .trace_err("Failed to backup block aggregation storage database")?;

        Ok(())
    }

    #[cfg(feature = "backup")]
    pub fn restore(
        restore_to: &std::path::Path,
        backup_dir: &std::path::Path,
    ) -> crate::database::Result<()> {
        use tempfile::TempDir;

        let temp_restore_dir = TempDir::new()
            .trace_err("Failed to create temporary restore directory")
            .map_err(|e| anyhow::anyhow!(e))?;

        Self::restore_database(backup_dir, temp_restore_dir.path())?;

        std::fs::rename(temp_restore_dir.path(), restore_to)
            .trace_err("Failed to move temporary restore directory")
            .map_err(|e| anyhow::anyhow!(e))?;

        // we don't return a CombinedDatabase here
        // because the consumer can use any db config while opening it
        Ok(())
    }

    #[cfg(feature = "backup")]
    fn restore_database(
        backup_dir: &std::path::Path,
        temp_restore_dir: &std::path::Path,
    ) -> crate::database::Result<()> {
        crate::state::rocks_db::RocksDb::<OnChain>::restore(temp_restore_dir, backup_dir)
            .trace_err("Failed to restore on-chain database")?;

        crate::state::rocks_db::RocksDb::<OffChain>::restore(
            temp_restore_dir,
            backup_dir,
        )
        .trace_err("Failed to restore off-chain database")?;

        crate::state::rocks_db::RocksDb::<Relayer>::restore(temp_restore_dir, backup_dir)
            .trace_err("Failed to restore relayer database")?;

        crate::state::rocks_db::RocksDb::<GasPriceDatabase>::restore(
            temp_restore_dir,
            backup_dir,
        )
        .trace_err("Failed to restore gas-price database")?;

        crate::state::rocks_db::RocksDb::<CompressionDatabase>::restore(
            temp_restore_dir,
            backup_dir,
        )
        .trace_err("Failed to restore compression database")?;

        #[cfg(feature = "rpc")]
        crate::state::rocks_db::RocksDb::<BlockAggregatorDatabase>::restore(
            temp_restore_dir,
            backup_dir,
        )
        .trace_err("Failed to restore block aggregation storage database")?;

        Ok(())
    }

    #[cfg(feature = "rocksdb")]
    pub fn open(
        path: &std::path::Path,
        state_rewind_policy: StateRewindPolicy,
        database_config: DatabaseConfig,
    ) -> crate::database::Result<Self> {
        // Split the fds in equitable manner between the databases

        let max_fds = match database_config.max_fds {
            -1 => -1,
            _ => database_config.max_fds.saturating_div(4),
        };

        // TODO: Use different cache sizes for different databases
        let on_chain = Database::open_rocksdb(
            path,
            state_rewind_policy,
            DatabaseConfig {
                max_fds,
                ..database_config
            },
        )?;
        let off_chain = Database::open_rocksdb(
            path,
            state_rewind_policy,
            DatabaseConfig {
                max_fds,
                ..database_config
            },
        )?;
        let relayer = Database::open_rocksdb(
            path,
            state_rewind_policy,
            DatabaseConfig {
                max_fds,
                ..database_config
            },
        )?;
        let gas_price = Database::open_rocksdb(
            path,
            state_rewind_policy,
            DatabaseConfig {
                max_fds,
                ..database_config
            },
        )?;
        let compression = Database::open_rocksdb(
            path,
            state_rewind_policy,
            DatabaseConfig {
                max_fds,
                ..database_config
            },
        )?;
        #[cfg(feature = "rpc")]
        let block_aggregation_storage = Database::open_rocksdb(
            path,
            state_rewind_policy,
            DatabaseConfig {
                max_fds,
                ..database_config
            },
        )?;

        Ok(Self {
            on_chain,
            off_chain,
            relayer,
            gas_price,
            compression,
            #[cfg(feature = "rpc")]
            block_aggregation_storage,
        })
    }

    /// A test-only temporary rocksdb database with given rewind policy.
    #[cfg(feature = "rocksdb")]
    pub fn temp_database_with_state_rewind_policy(
        state_rewind_policy: StateRewindPolicy,
        database_config: DatabaseConfig,
    ) -> DatabaseResult<Self> {
        Ok(Self {
            on_chain: Database::rocksdb_temp(state_rewind_policy, database_config)?,
            off_chain: Database::rocksdb_temp(state_rewind_policy, database_config)?,
            relayer: Default::default(),
            gas_price: Default::default(),
            compression: Default::default(),
            #[cfg(feature = "rpc")]
            block_aggregation_storage: Default::default(),
        })
    }

    pub fn from_config(config: &CombinedDatabaseConfig) -> DatabaseResult<Self> {
        let combined_database = match config.database_type {
            #[cfg(feature = "rocksdb")]
            DbType::RocksDb => {
                // use a default tmp rocksdb if no path is provided
                if config.database_path.as_os_str().is_empty() {
                    tracing::warn!(
                        "No RocksDB path configured, initializing database with a tmp directory"
                    );
                    CombinedDatabase::temp_database_with_state_rewind_policy(
                        config.state_rewind_policy,
                        config.database_config,
                    )?
                } else {
                    tracing::info!(
                        "Opening database {:?} with cache size \"{:?}\" and state rewind policy \"{:?}\"",
                        config.database_path,
                        config.database_config.cache_capacity,
                        config.state_rewind_policy,
                    );
                    CombinedDatabase::open(
                        &config.database_path,
                        config.state_rewind_policy,
                        config.database_config,
                    )?
                }
            }
            DbType::InMemory => CombinedDatabase::in_memory(),
            #[cfg(not(feature = "rocksdb"))]
            _ => CombinedDatabase::in_memory(),
        };

        Ok(combined_database)
    }

    pub fn in_memory() -> Self {
        Self::new(
            Database::in_memory(),
            Database::in_memory(),
            Database::in_memory(),
            Database::in_memory(),
            Database::in_memory(),
            #[cfg(feature = "rpc")]
            Database::in_memory(),
        )
    }

    pub fn check_version(&self) -> StorageResult<()> {
        self.on_chain.check_version()?;
        self.off_chain.check_version()?;
        self.relayer.check_version()?;
        self.gas_price.check_version()?;
        self.compression.check_version()?;
        #[cfg(feature = "rpc")]
        self.block_aggregation_storage.check_version()?;
        Ok(())
    }

    pub fn on_chain(&self) -> &Database<OnChain> {
        &self.on_chain
    }

    pub fn compression(&self) -> &Database<CompressionDatabase> {
        &self.compression
    }

    #[cfg(feature = "rpc")]
    pub fn block_aggregation_storage(&self) -> &Database<BlockAggregatorDatabase> {
        &self.block_aggregation_storage
    }

    #[cfg(feature = "rpc")]
    pub fn block_aggregation_storage_mut(
        &mut self,
    ) -> &mut Database<BlockAggregatorDatabase> {
        &mut self.block_aggregation_storage
    }

    #[cfg(any(feature = "test-helpers", test))]
    pub fn on_chain_mut(&mut self) -> &mut Database<OnChain> {
        &mut self.on_chain
    }

    pub fn off_chain(&self) -> &Database<OffChain> {
        &self.off_chain
    }

    #[cfg(any(feature = "test-helpers", test))]
    pub fn off_chain_mut(&mut self) -> &mut Database<OffChain> {
        &mut self.off_chain
    }

    /// Offline prune of history older than `retention` (relative to `now`).
    ///
    /// Delete scope **B**: offchain indexes/statuses/`Old*` **and** aged onchain
    /// `FuelBlocks` / `Transactions` / sealed consensus. Keeps live Coins /
    /// Contracts* / UTXO. See [`crate::database::history_retention`].
    pub fn prune_history(
        &mut self,
        retention: std::time::Duration,
        now: fuel_core_types::tai64::Tai64,
    ) -> StorageResult<crate::database::history_retention::HistoryPruneReport> {
        use crate::database::history_retention::{
            cutoff_time,
            prune_history,
            resolve_prune_before,
        };

        let cutoff = cutoff_time(now, retention);
        let resolve_started = std::time::Instant::now();
        let Some(prune_before) =
            resolve_prune_before(&self.on_chain, &self.off_chain, cutoff)?
        else {
            // Nothing new to delete; still report the persisted actual cutoff
            // (first kept height) so logs match the DB metadata.
            let stored =
                crate::database::history_retention::stored_cutoff(&self.off_chain)?;
            if stored.is_none() {
                // No stored cutoff: a prune by an older image (wider window now)
                // can still leave owner-index tombstones. Drop them; the cutoff
                // stays unknown because this run cannot prove it.
                crate::database::history_retention::compact_owner_index(&self.off_chain);
            }
            tracing::info!(
                ?stored,
                "History prune: nothing older than the retention window"
            );
            return Ok(crate::database::history_retention::HistoryPruneReport {
                prune_before: stored,
                ..Default::default()
            });
        };
        tracing::info!(
            ?prune_before,
            resolve_secs = resolve_started.elapsed().as_secs(),
            "History prune: resolved bound, deleting heights below it"
        );
        prune_history(
            &mut self.on_chain,
            &mut self.off_chain,
            prune_before,
            cutoff,
        )
    }

    /// Backward-compatible alias for [`Self::prune_history`].
    pub fn prune_offchain_history(
        &mut self,
        retention: std::time::Duration,
        now: fuel_core_types::tai64::Tai64,
    ) -> StorageResult<crate::database::history_retention::HistoryPruneReport> {
        self.prune_history(retention, now)
    }

    /// Open RocksDB at `path`, prune history (scope B), then shut down handles.
    ///
    /// Intended for prune-before-`archive backup`. Node must not hold the DB open.
    ///
    /// `cache_capacity` is the RocksDB cache budget in bytes **per database**
    /// (block cache and row cache each take one third). See
    /// [`crate::database::history_retention::DEFAULT_PRUNE_CACHE_CAPACITY`].
    #[cfg(feature = "rocksdb")]
    pub fn prune_history_at(
        path: &std::path::Path,
        retention: std::time::Duration,
        now: fuel_core_types::tai64::Tai64,
        cache_capacity: usize,
    ) -> anyhow::Result<crate::database::history_retention::HistoryPruneReport> {
        use crate::state::{
            historical_rocksdb::StateRewindPolicy,
            rocks_db::{
                ColumnsPolicy,
                DatabaseConfig,
            },
        };

        let open_started = std::time::Instant::now();
        let mut db = Self::open(
            path,
            StateRewindPolicy::NoRewind,
            DatabaseConfig {
                cache_capacity: Some(cache_capacity),
                max_fds: -1,
                columns_policy: ColumnsPolicy::Lazy,
            },
        )?;
        tracing::info!(
            cache_capacity,
            open_secs = open_started.elapsed().as_secs(),
            "History prune: databases opened"
        );
        let report = db.prune_history(retention, now)?;
        db.shutdown();
        Ok(report)
    }

    /// Backward-compatible alias for [`Self::prune_history_at`].
    #[cfg(feature = "rocksdb")]
    pub fn prune_offchain_history_at(
        path: &std::path::Path,
        retention: std::time::Duration,
        now: fuel_core_types::tai64::Tai64,
    ) -> anyhow::Result<crate::database::history_retention::HistoryPruneReport> {
        Self::prune_history_at(
            path,
            retention,
            now,
            crate::database::history_retention::DEFAULT_PRUNE_CACHE_CAPACITY,
        )
    }

    pub fn relayer(&self) -> &Database<Relayer> {
        &self.relayer
    }

    #[cfg(any(feature = "test-helpers", test))]
    pub fn relayer_mut(&mut self) -> &mut Database<Relayer> {
        &mut self.relayer
    }

    pub fn gas_price(&self) -> &Database<GasPriceDatabase> {
        &self.gas_price
    }

    #[cfg(any(feature = "test-helpers", test))]
    pub fn gas_price_mut(&mut self) -> &mut Database<GasPriceDatabase> {
        &mut self.gas_price
    }

    #[cfg(feature = "test-helpers")]
    pub fn read_state_config(&self) -> StorageResult<StateConfig> {
        use fuel_core_chain_config::AddTable;
        use fuel_core_producer::ports::BlockProducerDatabase;
        use fuel_core_storage::transactional::AtomicView;
        use fuel_core_types::fuel_vm::BlobData;
        use itertools::Itertools;
        let mut builder = StateConfigBuilder::default();

        macro_rules! add_tables {
            ($($table: ty),*) => {
                $(
                    let table = self
                        .on_chain()
                        .entries::<$table>(None, fuel_core_storage::iter::IterDirection::Forward)
                        .try_collect()?;
                    builder.add(table);
                )*
            };
        }

        add_tables!(
            Coins,
            Messages,
            BlobData,
            ContractsAssets,
            ContractsState,
            ContractsRawCode,
            ContractsLatestUtxo
        );

        let view = self.on_chain().latest_view()?;
        let latest_block = view.latest_block()?;
        let blocks_root =
            view.block_header_merkle_root(latest_block.header().height())?;
        let state_config =
            builder.build(Some(fuel_core_chain_config::LastBlockConfig::from_header(
                latest_block.header(),
                blocks_root,
            )))?;

        Ok(state_config)
    }

    /// Rollbacks the state of the blockchain to a specific block height.
    pub fn rollback_to<S>(
        &mut self,
        target_block_height: BlockHeight,
        shutdown_listener: &mut S,
    ) -> anyhow::Result<()>
    where
        S: ShutdownListener,
    {
        while !shutdown_listener.is_cancelled() {
            let on_chain_height = self
                .on_chain()
                .latest_height_from_metadata()?
                .ok_or(anyhow::anyhow!("on-chain database doesn't have height"))?;

            let off_chain_height = self
                .off_chain()
                .latest_height_from_metadata()?
                .ok_or(anyhow::anyhow!("off-chain database doesn't have height"))?;

            let gas_price_chain_height =
                self.gas_price().latest_height_from_metadata()?;
            let gas_price_rolled_back = is_equal_or_less_than_or_none(
                gas_price_chain_height,
                target_block_height,
            );

            let compression_db_height =
                self.compression().latest_height_from_metadata()?;
            let compression_db_rolled_back =
                is_equal_or_less_than_or_none(compression_db_height, target_block_height);

            #[cfg(feature = "rpc")]
            {
                let block_aggregation_storage_height = self
                    .block_aggregation_storage()
                    .latest_height_from_metadata()?;
                let block_aggregation_storage_rolled_back = is_equal_or_less_than_or_none(
                    block_aggregation_storage_height,
                    target_block_height,
                );

                if on_chain_height == target_block_height
                    && off_chain_height == target_block_height
                    && gas_price_rolled_back
                    && compression_db_rolled_back
                    && block_aggregation_storage_rolled_back
                {
                    break;
                }
            }

            #[cfg(not(feature = "rpc"))]
            {
                if on_chain_height == target_block_height
                    && off_chain_height == target_block_height
                    && gas_price_rolled_back
                    && compression_db_rolled_back
                {
                    break;
                }
            }

            if on_chain_height < target_block_height {
                return Err(anyhow::anyhow!(
                    "on-chain database height({on_chain_height}) \
                    is less than target height({target_block_height})"
                ));
            }

            if off_chain_height < target_block_height {
                return Err(anyhow::anyhow!(
                    "off-chain database height({off_chain_height}) \
                    is less than target height({target_block_height})"
                ));
            }

            if let Some(gas_price_chain_height) = gas_price_chain_height
                && gas_price_chain_height < target_block_height
            {
                return Err(anyhow::anyhow!(
                    "gas-price database height({gas_price_chain_height}) \
                    is less than target height({target_block_height})"
                ));
            }

            if let Some(compression_db_height) = compression_db_height
                && compression_db_height < target_block_height
            {
                return Err(anyhow::anyhow!(
                    "compression database height({compression_db_height}) \
                    is less than target height({target_block_height})"
                ));
            }

            if on_chain_height > target_block_height {
                self.on_chain().rollback_last_block()?;
            }

            if off_chain_height > target_block_height {
                self.off_chain().rollback_last_block()?;
            }

            if let Some(gas_price_chain_height) = gas_price_chain_height
                && gas_price_chain_height > target_block_height
            {
                self.gas_price().rollback_last_block()?;
            }

            if let Some(compression_db_height) = compression_db_height
                && compression_db_height > target_block_height
            {
                self.compression().rollback_last_block()?;
            }

            #[cfg(feature = "rpc")]
            {
                let block_aggregation_storage_height = self
                    .block_aggregation_storage()
                    .latest_height_from_metadata()?;

                if let Some(block_aggregation_storage_height) =
                    block_aggregation_storage_height
                    && block_aggregation_storage_height > target_block_height
                {
                    self.block_aggregation_storage().rollback_last_block()?;
                }
            }
        }

        if shutdown_listener.is_cancelled() {
            return Err(anyhow::anyhow!(
                "Stop the rollback due to shutdown signal received"
            ));
        }

        Ok(())
    }

    /// Rollbacks the state of the relayer to a specific block height.
    pub fn rollback_relayer_to<S>(
        &self,
        target_da_height: DaBlockHeight,
        shutdown_listener: &mut S,
    ) -> anyhow::Result<()>
    where
        S: ShutdownListener,
    {
        while !shutdown_listener.is_cancelled() {
            let relayer_db_height = self.relayer().latest_height_from_metadata()?;
            let relayer_db_rolled_back =
                is_equal_or_none(relayer_db_height, target_da_height);

            if relayer_db_rolled_back {
                break;
            }

            if let Some(relayer_db_height) = relayer_db_height
                && relayer_db_height < target_da_height
            {
                return Err(anyhow::anyhow!(
                    "relayer database height({relayer_db_height}) \
                    is less than target height({target_da_height})"
                ));
            }

            if let Some(relayer_db_height) = relayer_db_height
                && relayer_db_height > target_da_height
            {
                self.relayer().rollback_last_block()?;
            }
        }

        if shutdown_listener.is_cancelled() {
            return Err(anyhow::anyhow!(
                "Stop the rollback due to shutdown signal received"
            ));
        }

        Ok(())
    }

    /// This function is fundamentally different from `rollback_to` in that it
    /// will rollback the off-chain/gas-price databases if they are ahead of the
    /// on-chain database. If they don't have a height or are behind the on-chain
    /// we leave it to the caller to decide how to bring them up to date.
    /// We don't rollback the on-chain database as it is the source of truth.
    /// The target height of the rollback is the latest height of the on-chain database.
    pub fn sync_aux_db_heights<S>(&self, shutdown_listener: &mut S) -> anyhow::Result<()>
    where
        S: ShutdownListener,
    {
        while !shutdown_listener.is_cancelled() {
            let on_chain_height = match self.on_chain().latest_height_from_metadata()? {
                Some(height) => height,
                None => break, // Exit loop if on-chain height is None
            };

            let off_chain_height = self.off_chain().latest_height_from_metadata()?;
            let gas_price_height = self.gas_price().latest_height_from_metadata()?;

            // Handle off-chain rollback if necessary
            if let Some(off_height) = off_chain_height
                && off_height > on_chain_height
            {
                self.off_chain().rollback_last_block()?;
            }

            // Handle gas price rollback if necessary
            if let Some(gas_height) = gas_price_height
                && gas_height > on_chain_height
            {
                self.gas_price().rollback_last_block()?;
            }

            // If both off-chain and gas price heights are synced, break
            if off_chain_height.is_none_or(|h| h <= on_chain_height)
                && gas_price_height.is_none_or(|h| h <= on_chain_height)
            {
                break;
            }
        }

        Ok(())
    }

    pub fn shutdown(self) {
        self.on_chain.shutdown();
        self.off_chain.shutdown();
        self.relayer.shutdown();
        self.gas_price.shutdown();
        self.compression.shutdown();
        #[cfg(feature = "rpc")]
        self.block_aggregation_storage.shutdown();
    }
}

/// A trait for listening to shutdown signals.
pub trait ShutdownListener {
    /// Returns true if the shutdown signal has been received.
    fn is_cancelled(&self) -> bool;
}

/// A genesis database that combines the on-chain, off-chain and relayer
/// genesis databases into one entity.
#[derive(Default, Clone)]
pub struct CombinedGenesisDatabase {
    pub on_chain: GenesisDatabase<OnChain>,
    pub off_chain: GenesisDatabase<OffChain>,
}

impl CombinedGenesisDatabase {
    pub fn on_chain(&self) -> &GenesisDatabase<OnChain> {
        &self.on_chain
    }

    pub fn off_chain(&self) -> &GenesisDatabase<OffChain> {
        &self.off_chain
    }
}

fn is_equal_or_none<T: PartialEq>(maybe_left: Option<T>, right: T) -> bool {
    maybe_left.map(|left| left == right).unwrap_or(true)
}

fn is_equal_or_less_than_or_none<T: PartialOrd>(maybe_left: Option<T>, right: T) -> bool {
    maybe_left.map(|left| left <= right).unwrap_or(true)
}

#[allow(non_snake_case)]
#[cfg(feature = "backup")]
#[cfg(test)]
mod tests {
    use super::*;
    use fuel_core_storage::{
        StorageAsMut,
        StorageAsRef,
    };
    use fuel_core_types::{
        entities::coins::coin::CompressedCoin,
        fuel_tx::UtxoId,
    };
    use tempfile::TempDir;

    #[test]
    fn backup_and_restore__works_correctly__happy_path() {
        // given
        let db_dir = TempDir::new().unwrap();
        let mut combined_db = CombinedDatabase::open(
            db_dir.path(),
            StateRewindPolicy::NoRewind,
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();
        let key = UtxoId::new(Default::default(), Default::default());
        let expected_value = CompressedCoin::default();

        let on_chain_db = combined_db.on_chain_mut();
        on_chain_db
            .storage_as_mut::<Coins>()
            .insert(&key, &expected_value)
            .unwrap();
        drop(combined_db);

        // when
        let backup_dir = TempDir::new().unwrap();
        CombinedDatabase::backup(db_dir.path(), backup_dir.path()).unwrap();

        // then
        let restore_dir = TempDir::new().unwrap();
        CombinedDatabase::restore(restore_dir.path(), backup_dir.path()).unwrap();
        let restored_db = CombinedDatabase::open(
            restore_dir.path(),
            StateRewindPolicy::NoRewind,
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();

        let restored_on_chain_db = restored_db.on_chain();
        let restored_value = restored_on_chain_db
            .storage::<Coins>()
            .get(&key)
            .unwrap()
            .unwrap()
            .into_owned();
        assert_eq!(expected_value, restored_value);

        // cleanup
        std::fs::remove_dir_all(db_dir.path()).unwrap();
        std::fs::remove_dir_all(backup_dir.path()).unwrap();
        std::fs::remove_dir_all(restore_dir.path()).unwrap();
    }

    #[test]
    fn backup__when_backup_fails_it_should_not_leave_any_residue() {
        use std::os::unix::fs::PermissionsExt;

        // given
        let db_dir = TempDir::new().unwrap();
        let mut combined_db = CombinedDatabase::open(
            db_dir.path(),
            StateRewindPolicy::NoRewind,
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();
        let key = UtxoId::new(Default::default(), Default::default());
        let expected_value = CompressedCoin::default();

        let on_chain_db = combined_db.on_chain_mut();
        on_chain_db
            .storage_as_mut::<Coins>()
            .insert(&key, &expected_value)
            .unwrap();
        drop(combined_db);

        // when
        // we set the permissions of db_dir to not allow reading
        std::fs::set_permissions(db_dir.path(), std::fs::Permissions::from_mode(0o030))
            .unwrap();
        let backup_dir = TempDir::new().unwrap();

        // then
        CombinedDatabase::backup(db_dir.path(), backup_dir.path())
            .expect_err("Backup should fail");
        let backup_dir_contents = std::fs::read_dir(backup_dir.path()).unwrap();
        assert_eq!(backup_dir_contents.count(), 0);

        // cleanup
        std::fs::set_permissions(db_dir.path(), std::fs::Permissions::from_mode(0o770))
            .unwrap();
        std::fs::remove_dir_all(db_dir.path()).unwrap();
        std::fs::remove_dir_all(backup_dir.path()).unwrap();
    }

    #[test]
    fn restore__when_restore_fails_it_should_not_leave_any_residue() {
        use std::os::unix::fs::PermissionsExt;

        // given
        let db_dir = TempDir::new().unwrap();
        let mut combined_db = CombinedDatabase::open(
            db_dir.path(),
            StateRewindPolicy::NoRewind,
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();
        let key = UtxoId::new(Default::default(), Default::default());
        let expected_value = CompressedCoin::default();

        let on_chain_db = combined_db.on_chain_mut();
        on_chain_db
            .storage_as_mut::<Coins>()
            .insert(&key, &expected_value)
            .unwrap();
        drop(combined_db);

        let backup_dir = TempDir::new().unwrap();
        CombinedDatabase::backup(db_dir.path(), backup_dir.path()).unwrap();

        // when
        // we set the permissions of backup_dir to not allow reading
        std::fs::set_permissions(
            backup_dir.path(),
            std::fs::Permissions::from_mode(0o030),
        )
        .unwrap();
        let restore_dir = TempDir::new().unwrap();

        // then
        CombinedDatabase::restore(restore_dir.path(), backup_dir.path())
            .expect_err("Restore should fail");
        let restore_dir_contents = std::fs::read_dir(restore_dir.path()).unwrap();
        assert_eq!(restore_dir_contents.count(), 0);

        // cleanup
        std::fs::set_permissions(
            backup_dir.path(),
            std::fs::Permissions::from_mode(0o770),
        )
        .unwrap();
        std::fs::remove_dir_all(db_dir.path()).unwrap();
        std::fs::remove_dir_all(backup_dir.path()).unwrap();
        std::fs::remove_dir_all(restore_dir.path()).unwrap();
    }

    #[test]
    fn backup__should_be_successful_if_db_is_already_opened() {
        // given
        let db_dir = TempDir::new().unwrap();
        let mut combined_db = CombinedDatabase::open(
            db_dir.path(),
            StateRewindPolicy::NoRewind,
            DatabaseConfig::config_for_tests(),
        )
        .unwrap();
        let key = UtxoId::new(Default::default(), Default::default());
        let expected_value = CompressedCoin::default();

        let on_chain_db = combined_db.on_chain_mut();
        on_chain_db
            .storage_as_mut::<Coins>()
            .insert(&key, &expected_value)
            .unwrap();

        // when
        let backup_dir = TempDir::new().unwrap();
        // no drop for combined_db

        // then
        let res = CombinedDatabase::backup(db_dir.path(), backup_dir.path());
        assert!(res.is_ok());

        // cleanup
        std::fs::remove_dir_all(db_dir.path()).unwrap();
        std::fs::remove_dir_all(backup_dir.path()).unwrap();
    }
}
