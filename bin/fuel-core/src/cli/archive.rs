use clap::{
    Parser,
    Subcommand,
};
use fuel_core::combined_database::CombinedDatabase;
use fuel_core_types::tai64::Tai64;

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Backup the database into multiple tar files for each database, then concatenate into a final tar
    Backup(BackupArgs),
    /// Restore the database from a tar archive
    Restore(RestoreArgs),
}

pub const DEFAULT_DB_TAR_FILE: &str = "db.tar";
#[derive(Debug, Parser)]
pub struct BackupArgs {
    /// Database directory to back up
    #[arg(long, help = "The source directory of the database to backup")]
    pub from: String,

    /// Destination directory where intermediate tar files will be created.
    ///
    /// Note: Backup produces multiple tar chunks here, for each database,
    /// then concatenates them into the final tar file (see --file-name).
    #[arg(long, help = "The destination directory for the backup tar files")]
    pub to: String,

    /// Name of the final tar file (default: db.tar)
    #[arg(
        long,
        default_value = DEFAULT_DB_TAR_FILE,
        help = "The name of the tar file to create"
    )]
    pub file_name: String,

    /// Offline prune history older than this duration before backup (e.g. `30d`).
    /// Prunes the `--from` database in place, then backs it up: the pruned history
    /// is gone from `--from` even if the backup step fails. Snapshot the volume
    /// first if you need a way back. Needs `--prune-in-place`.
    /// Deletes offchain indexes/statuses and aged onchain blocks/txs (scope B);
    /// keeps live Coins/Contracts/UTXO. Never use `--db-prune` for retention
    /// (that flag destroys the DB). Full Archive must leave this unset.
    #[arg(long = "history-retention", env)]
    pub history_retention: Option<humantime::Duration>,

    /// Confirms that `--history-retention` may delete history from the `--from`
    /// database in place. Required with `--history-retention`. It has no env var
    /// on purpose, so it must be set on the command line.
    #[arg(long = "prune-in-place")]
    pub prune_in_place: bool,

    /// RocksDB cache budget in MiB **per database** for the history prune
    /// (block cache and row cache each take one third). A small cache makes the
    /// prune re-read index/filter blocks from disk. Size it below the memory limit.
    #[arg(long = "history-retention-cache-mib", env, default_value_t = DEFAULT_PRUNE_CACHE_MIB)]
    pub history_retention_cache_mib: usize,
}

/// Default for `--history-retention-cache-mib`; matches `DEFAULT_PRUNE_CACHE_CAPACITY`.
const DEFAULT_PRUNE_CACHE_MIB: usize = 4 * 1024;

#[derive(Debug, Parser)]
pub struct RestoreArgs {
    /// Path to the backup tar file to restore from
    #[arg(long, help = "The source tar file to restore data from")]
    pub from: String,

    /// Destination directory where the database will be restored
    #[arg(long, help = "The target directory to restore the database into")]
    pub to: String,
}

pub fn exec(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Backup(args) => {
            let history_prune = history_prune_options(&args)?;
            backup(&args.from, &args.to, &args.file_name, history_prune)
        }
        Command::Restore(args) => restore(&args.to, &args.from),
    }
}

/// Prune settings from the backup args. `--history-retention` changes `--from`
/// in place, so it is refused unless `--prune-in-place` is also set.
pub fn history_prune_options(
    args: &BackupArgs,
) -> anyhow::Result<Option<HistoryPruneOptions>> {
    let Some(retention) = args.history_retention else {
        return Ok(None);
    };
    if !args.prune_in_place {
        anyhow::bail!(
            "--history-retention deletes history from the --from database in place, \
             and that is not undone if the backup fails. Snapshot the volume first, \
             then add --prune-in-place to confirm."
        );
    }
    Ok(Some(HistoryPruneOptions {
        retention: retention.into(),
        cache_bytes: args
            .history_retention_cache_mib
            .saturating_mul(1024)
            .saturating_mul(1024),
    }))
}

/// Offline history prune settings for `archive backup`.
#[derive(Debug, Clone, Copy)]
pub struct HistoryPruneOptions {
    pub retention: std::time::Duration,
    /// RocksDB cache budget in bytes, per database.
    pub cache_bytes: usize,
}

fn maybe_prune_before_backup(
    db_dir: &str,
    history_prune: Option<HistoryPruneOptions>,
) -> anyhow::Result<()> {
    if let Some(options) = history_prune {
        tracing::info!(
            retention = ?options.retention,
            cache_bytes = options.cache_bytes,
            "Pruning history (scope B) before archive backup"
        );
        let started = std::time::Instant::now();
        let report = CombinedDatabase::prune_history_at(
            db_dir.as_ref(),
            options.retention,
            Tai64::now(),
            options.cache_bytes,
        )?;
        tracing::info!(
            ?report,
            elapsed_secs = started.elapsed().as_secs(),
            "History prune complete"
        );
    }
    Ok(())
}

#[cfg(not(feature = "archive"))]
pub fn backup(
    db_dir: &str,
    backup_path: &str,
    _: &str,
    history_prune: Option<HistoryPruneOptions>,
) -> anyhow::Result<()> {
    maybe_prune_before_backup(db_dir, history_prune)?;
    CombinedDatabase::backup(db_dir.as_ref(), backup_path.as_ref())?;
    Ok(())
}

#[cfg(feature = "archive")]
pub fn backup(
    db_dir: &str,
    backup_path: &str,
    tar_file_name: &str,
    history_prune: Option<HistoryPruneOptions>,
) -> anyhow::Result<()> {
    maybe_prune_before_backup(db_dir, history_prune)?;
    let tmp_dir = tempfile::TempDir::new()?;
    CombinedDatabase::backup(db_dir.as_ref(), tmp_dir.path())?;
    archiver::add_to_archive(tmp_dir.path(), backup_path.as_ref(), tar_file_name)?;
    Ok(())
}

#[cfg(not(feature = "archive"))]
pub fn restore(restore_to: &str, backup_path: &str) -> anyhow::Result<()> {
    CombinedDatabase::restore(restore_to.as_ref(), backup_path.as_ref())?;
    Ok(())
}

#[cfg(feature = "archive")]
pub fn restore(restore_to: &str, backup_path: &str) -> anyhow::Result<()> {
    let tmp_dir = tempfile::TempDir::new()?;
    archiver::extract_from_archive(backup_path.as_ref(), tmp_dir.path())?;
    CombinedDatabase::restore(restore_to.as_ref(), tmp_dir.path())?;
    Ok(())
}

#[cfg(feature = "archive")]
mod archiver {
    use anyhow::anyhow;
    use rayon::prelude::*;
    use std::{
        fs::{
            self,
            File,
        },
        io::{
            BufReader,
            BufWriter,
            Write,
        },
        os::unix::fs::PermissionsExt,
        path::{
            Path,
            PathBuf,
        },
    };
    use tar::{
        Archive,
        Builder,
        Header,
    };

    pub fn add_to_archive(
        src_dir: &Path,
        dest_path: &Path,
        db_file_name: &str,
    ) -> anyhow::Result<()> {
        let top_level_dirs = fs::read_dir(src_dir)?
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let path = entry.path();
                if path.is_dir() { Some(path) } else { None }
            })
            .collect::<Vec<_>>();

        let tar_paths = top_level_dirs
            .par_iter()
            .map(|dir| {
                let dir_name = dir
                    .file_name()
                    .ok_or(anyhow!("Failed to get the directory name."))?
                    .to_str()
                    .ok_or(anyhow!("Failed to get the directory name."))?;
                let tar_path = dest_path.join(format!("{}.tar", dir_name));
                let writer = BufWriter::new(File::create(&tar_path)?);
                let mut tar = Builder::new(writer);

                let files = collect_files(dir, dir)?
                    .into_iter()
                    .map(|(rel, abs)| {
                        let metadata = abs.metadata()?;
                        let mut header = Header::new_gnu();
                        let path = Path::new(&dir_name).join(rel);
                        header.set_path(path)?;
                        header.set_size(metadata.len());
                        header.set_mode(metadata.permissions().mode());
                        header.set_mtime(
                            metadata
                                .modified()?
                                .duration_since(std::time::UNIX_EPOCH)?
                                .as_secs(),
                        );
                        header.set_cksum();
                        Ok((header, abs))
                    })
                    .collect::<Result<Vec<_>, anyhow::Error>>()?;

                for (header, path) in files {
                    tar.append(&header, File::open(path)?)?;
                }

                tar.finish()?;
                Ok::<_, anyhow::Error>(tar_path)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let mut final_writer =
            BufWriter::new(File::create(dest_path.join(db_file_name))?);
        for tar_path in tar_paths {
            let mut reader = BufReader::new(File::open(tar_path)?);
            std::io::copy(&mut reader, &mut final_writer)?;
            final_writer.flush()?;
        }

        Ok(())
    }

    pub fn extract_from_archive(src_file: &Path, dest_dir: &Path) -> anyhow::Result<()> {
        let reader = BufReader::new(File::open(src_file)?);
        let mut archive = Archive::new(reader);
        archive.set_ignore_zeros(true); // Because we've concatenated all the individual tars to db.tar
        archive.unpack(dest_dir)?;

        Ok(())
    }

    fn collect_files(
        path: &Path,
        base_path: &Path,
    ) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let path = entry.path();
            let relative_path = path.strip_prefix(base_path)?.to_path_buf();

            if path.is_file() {
                files.push((relative_path, path));
            } else if path.is_dir() {
                files.extend(collect_files(&path, base_path)?);
            }
        }
        Ok(files)
    }
}
