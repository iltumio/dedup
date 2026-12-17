use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use dedup_core::{BuiltinScanPreset, ScanOptions, ScanRule, ScanRuleAction, Store};

#[derive(Parser)]
#[command(name = "dedup", about = "Content-addressed file deduplication tool")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum SnapshotAction {
    /// Save a named version of the current archive tree.
    Create { name: String },
    /// List saved versions.
    List,
    /// Drop one version. Run gc separately to reclaim storage.
    Delete { name: String },
}

#[derive(Subcommand)]
enum Commands {
    /// Verify all live and snapshot contents and the duplicate index.
    Verify {
        #[arg(long, default_value = ".store")]
        store: PathBuf,
        /// Rebuild the duplicate index after checking data integrity.
        #[arg(long)]
        repair_index: bool,
    },
    /// Show physical blob, database, shared and reclaimable bytes.
    Stats {
        #[arg(long, default_value = ".store")]
        store: PathBuf,
    },
    /// Verify the archive and preview unreferenced blobs and manifests.
    Gc {
        #[arg(long, default_value = ".store")]
        store: PathBuf,
        /// Permanently remove verified orphans. Preview is the default.
        #[arg(long, conflicts_with = "dry_run")]
        apply: bool,
        /// List each blob path and manifest without removing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Manage immutable, named versions of the archive.
    Snapshot {
        #[arg(long, global = true, default_value = ".store")]
        store: PathBuf,
        #[command(subcommand)]
        action: SnapshotAction,
    },
    /// Restore a directory or file into a new destination.
    Restore {
        #[arg(default_value = "/")]
        path: String,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        snapshot: Option<String>,
        #[arg(long, default_value = ".store")]
        store: PathBuf,
    },
    /// Upgrade a flat FastCDC archive to digest subdirectories. Re-run to resume.
    Optimize {
        #[arg(short = 'o', long, default_value = ".store")]
        store: PathBuf,
    },
    /// Migrate a legacy archive to FastCDC in a separate directory. Re-run to resume.
    Migrate {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        destination: PathBuf,
        /// Number of files to convert concurrently (1–32). May change on resume.
        #[arg(long, default_value_t = 4)]
        workers: usize,
        /// Minimum chunk size in bytes.
        #[arg(long, default_value_t = 16384)]
        min_chunk_size: u32,
        /// Target chunk size in bytes (power of two).
        #[arg(long, default_value_t = 65536)]
        avg_chunk_size: u32,
        /// Maximum chunk size in bytes.
        #[arg(long, default_value_t = 262144)]
        max_chunk_size: u32,
    },
    /// Scan a source directory and store files in content-addressed format.
    Scan {
        /// Source directory to scan.
        #[arg(short, long)]
        source: PathBuf,

        /// Store directory (will be created if it doesn't exist).
        #[arg(short = 'o', long, default_value = ".store")]
        store: PathBuf,

        /// Virtual path to place content under (e.g. "/photos/vacation").
        /// Defaults to "/" (root). Existing content is preserved.
        #[arg(short, long, default_value = "/")]
        target: String,

        /// Bundle each .git directory into one .git.tar archive blob.
        #[arg(long)]
        bundle_git_dirs: bool,

        /// Remove store entries under the target that no longer exist at the source.
        #[arg(long)]
        prune: bool,

        /// Preview removals without changing the archive.
        #[arg(long, requires = "prune")]
        dry_run: bool,

        /// Read and hash all files, even when size and timestamp match.
        #[arg(long)]
        verify: bool,

        /// Ignore directories named target.
        #[arg(long)]
        ignore_rust_target: bool,

        /// Ignore directories named node_modules.
        #[arg(long)]
        ignore_node_modules: bool,

        /// Ignore directories named .venv or venv.
        #[arg(long)]
        ignore_python_venv: bool,

        /// Ignore paths matching this full scan-relative regex. Repeatable.
        #[arg(long = "ignore-regex")]
        ignore_regexes: Vec<String>,

        /// Archive directories matching this full scan-relative regex. Repeatable.
        #[arg(long = "archive-regex")]
        archive_regexes: Vec<String>,
    },

    /// List contents of a virtual directory in the store.
    Ls {
        /// Virtual path to list (e.g. "/" or "/docs").
        #[arg(default_value = "/")]
        path: String,

        /// Store directory to read from.
        #[arg(short = 'o', long, default_value = ".store")]
        store: PathBuf,
    },

    /// Show metadata for a virtual file path.
    Info {
        /// Virtual file path (e.g. "/docs/readme.txt").
        path: String,

        /// Store directory to read from.
        #[arg(short = 'o', long, default_value = ".store")]
        store: PathBuf,
    },

    /// Find all duplicate file groups in the store.
    Duplicates {
        /// Store directory to read from.
        #[arg(short = 'o', long, default_value = ".store")]
        store: PathBuf,
    },

    /// Extract a file from the store to stdout or a destination path.
    Cat {
        /// Virtual file path to read.
        path: String,

        /// Optional output file (defaults to stdout).
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,

        /// Store directory to read from.
        #[arg(short = 's', long, default_value = ".store")]
        store: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Verify {
            store,
            repair_index,
        } => {
            let count = Store::open_existing(&store)?.verify(repair_index)?;
            println!("Verified {count} unique files across current paths and snapshots.");
            if repair_index {
                println!("Rebuilt duplicate index.");
            }
            Ok(())
        }
        Commands::Stats { store } => {
            let stats = Store::open_existing(&store)?.physical_stats()?;
            println!("Stored: {} B", stats.blob_bytes + stats.database_bytes);
            println!("Blobs: {} B", stats.blob_bytes);
            println!("Databases: {} B", stats.database_bytes);
            println!("Shared: {} B", stats.shared_bytes);
            println!("Reclaimable: {} B", stats.reclaimable_bytes);
            Ok(())
        }
        Commands::Gc {
            store,
            apply,
            dry_run,
        } => {
            let report = Store::open_existing(&store)?.gc(apply)?;
            if dry_run {
                for blob in &report.blobs {
                    println!("Would remove {}", blob.display());
                }
                for cid in &report.manifests {
                    println!("Would remove manifest {cid}");
                }
            }
            println!(
                "{} {} blobs ({} B) and {} manifests.",
                if apply { "Removed" } else { "Would remove" },
                report.blobs.len(),
                report.stats.reclaimable_bytes,
                report.manifests.len()
            );
            Ok(())
        }
        Commands::Snapshot { store, action } => {
            let archive = Store::open_existing(&store)?;
            match action {
                SnapshotAction::Create { name } => archive.metadata.create_snapshot(&name)?,
                SnapshotAction::List => {
                    for name in archive.metadata.snapshot_names()? {
                        println!("{name}")
                    }
                }
                SnapshotAction::Delete { name } => archive.metadata.delete_snapshot(&name)?,
            }
            Ok(())
        }
        Commands::Restore {
            store,
            path,
            output,
            snapshot,
        } => {
            let n = Store::open_existing(&store)?.restore(&path, &output, snapshot.as_deref())?;
            println!("Restored {n} files to {}", output.display());
            Ok(())
        }
        Commands::Optimize { store } => {
            let mut archive = Store::open_existing(&store)?;
            let moved = archive.content.upgrade_blob_layout()?;
            println!("Optimized blob layout: {moved} blobs relocated.");
            Ok(())
        }
        Commands::Migrate {
            source,
            destination,
            workers,
            min_chunk_size,
            avg_chunk_size,
            max_chunk_size,
        } => {
            let progress = dedup_core::migration::migrate_with_options(
                &source,
                &destination,
                dedup_core::ChunkingProfile {
                    version: 1,
                    min_size: min_chunk_size,
                    avg_size: avg_chunk_size,
                    max_size: max_chunk_size,
                },
                dedup_core::migration::MigrationOptions { workers },
                |progress| {
                    eprint!(
                        "\r  Verified {}/{} files ({}); {} active; processing {}/s; {:.0}s elapsed...",
                        progress.unique_files,
                        progress.total_unique_files,
                        format_size(progress.bytes_processed),
                        progress.active_files.len(),
                        format_size(progress.rate_bytes_per_second as u64),
                        progress.elapsed_seconds,
                    )
                },
                || false,
            )?;
            eprintln!();
            println!(
                "Migration complete: {} unique files ({} resumed).",
                progress.unique_files, progress.resumed_files
            );
            println!("FastCDC store: {}", destination.display());
            Ok(())
        }
        Commands::Scan {
            source,
            store,
            target,
            bundle_git_dirs,
            prune,
            dry_run,
            verify,
            ignore_rust_target,
            ignore_node_modules,
            ignore_python_venv,
            ignore_regexes,
            archive_regexes,
        } => cmd_scan(
            &source,
            &store,
            &target,
            ScanOptions {
                rules: build_scan_rules(
                    PresetFlags {
                        bundle_git_dirs,
                        ignore_rust_target,
                        ignore_node_modules,
                        ignore_python_venv,
                    },
                    &ignore_regexes,
                    &archive_regexes,
                ),
                prune_deleted: prune,
                verify,
                ..Default::default()
            },
            dry_run,
        ),
        Commands::Ls { path, store } => cmd_ls(&path, &store),
        Commands::Info { path, store } => cmd_info(&path, &store),
        Commands::Duplicates { store } => cmd_duplicates(&store),
        Commands::Cat {
            path,
            output,
            store,
        } => cmd_cat(&path, output.as_deref(), &store),
    }
}

#[derive(Debug, Clone, Copy)]
struct PresetFlags {
    bundle_git_dirs: bool,
    ignore_rust_target: bool,
    ignore_node_modules: bool,
    ignore_python_venv: bool,
}

fn build_scan_rules(
    presets: PresetFlags,
    ignore_regexes: &[String],
    archive_regexes: &[String],
) -> Vec<ScanRule> {
    let mut rules = Vec::new();

    if presets.bundle_git_dirs {
        rules.push(ScanRule::builtin(BuiltinScanPreset::Git));
    }
    if presets.ignore_rust_target {
        rules.push(ScanRule::builtin(BuiltinScanPreset::RustTarget));
    }
    if presets.ignore_node_modules {
        rules.push(ScanRule::builtin(BuiltinScanPreset::NodeModules));
    }
    if presets.ignore_python_venv {
        rules.push(ScanRule::builtin(BuiltinScanPreset::PythonVenv));
    }

    rules.extend(
        ignore_regexes
            .iter()
            .cloned()
            .map(|pattern| ScanRule::new(pattern, ScanRuleAction::Ignore)),
    );
    rules.extend(
        archive_regexes
            .iter()
            .cloned()
            .map(|pattern| ScanRule::new(pattern, ScanRuleAction::Archive)),
    );

    rules
}

fn cmd_scan(
    source: &Path,
    store_path: &Path,
    target: &str,
    options: ScanOptions,
    dry_run: bool,
) -> Result<()> {
    println!("Scanning: {}", source.display());
    println!("Store:    {}", store_path.display());
    println!("Target:   {target}");
    for rule in &options.rules {
        println!("{:?}: {}", rule.action, rule.pattern);
    }
    anyhow::ensure!(source.is_dir(), "source must be a directory");
    if store_path.try_exists()? {
        anyhow::ensure!(
            source.canonicalize()? != store_path.canonicalize()?,
            "source and archive must differ"
        );
    }
    if dry_run {
        let store = Store::open_existing(store_path)?;
        let removals = store.preview_prune(source, target, &options)?;
        for (path, is_dir) in &removals {
            println!("Would remove {path}{}", if *is_dir { "/" } else { "" });
        }
        println!("Would prune {} entries.", removals.len());
        return Ok(());
    }
    let store = Store::open(store_path).context("failed to open store")?;
    let stats = store
        .scan_into_with_options(source, target, options, |progress| {
            // Print progress every 100 files
            if progress.files_processed % 100 == 0 || progress.files_processed == 1 {
                eprint!(
                    "\r  Processed {} files ({})...",
                    progress.files_processed,
                    format_size(progress.bytes_processed)
                );
            }
        })
        .context("scan failed")?;

    eprintln!("\r                                                    ");
    println!("Scan complete!");
    println!("  Files:           {}", stats.total_files);
    println!("  Directories:     {}", stats.total_dirs);
    println!("  Unique files:    {}", stats.unique_blobs);
    println!("  Duplicate files: {}", stats.duplicate_files);
    println!("  Unchanged files: {}", stats.unchanged_files);
    println!("  Pruned entries:  {}", stats.pruned_entries);
    println!(
        "  Original size:   {}",
        format_size(stats.total_original_bytes)
    );
    println!(
        "  Stored size:     {}",
        format_size(stats.total_stored_bytes)
    );

    if stats.total_stored_bytes > stats.total_original_bytes {
        println!(
            "  Storage overhead: {}",
            format_size(stats.total_stored_bytes - stats.total_original_bytes)
        );
    } else if stats.total_original_bytes > 0 {
        let saved_bytes = stats
            .total_original_bytes
            .saturating_sub(stats.total_stored_bytes);
        let ratio = stats.total_stored_bytes as f64 / stats.total_original_bytes as f64;
        let saved_pct = (1.0 - ratio) * 100.0;
        println!(
            "  Space saved:     {} ({:.1}%)",
            format_size(saved_bytes),
            saved_pct
        );
    }

    if stats.skipped_files > 0 {
        println!("  Skipped entries: {}", stats.skipped_files);
        if let Some(ref log_path) = stats.errors_log_path {
            println!("  Error log:       {log_path}");
        }
    }

    Ok(())
}

fn cmd_ls(path: &str, store_path: &Path) -> Result<()> {
    let store = Store::open_existing(store_path).context("failed to open store")?;
    let entries = store.list_dir(path).context("failed to list directory")?;

    if entries.is_empty() {
        println!("(empty directory or path not found)");
        return Ok(());
    }

    for entry in &entries {
        if entry.is_dir {
            println!("  {}  {}/", pad_size("DIR"), entry.name);
        } else {
            println!("  {}  {}", pad_size(&format_size(entry.size)), entry.name);
        }
    }

    Ok(())
}

fn cmd_info(path: &str, store_path: &Path) -> Result<()> {
    let store = Store::open_existing(store_path).context("failed to open store")?;

    match store.get_file(path)? {
        Some(meta) => {
            let cid = dedup_core::cid::cid_from_bytes(&meta.cid)?;
            let cid_str = dedup_core::cid::cid_to_string(&cid);

            println!("Path:            {path}");
            println!("CID:             {cid_str}");
            println!(
                "Original size:   {} ({})",
                meta.original_size,
                format_size(meta.original_size)
            );
            println!(
                "Compressed size: {} ({})",
                meta.compressed_size,
                format_size(meta.compressed_size)
            );
            println!("Modified:        {}", meta.modified);
            println!("Created:         {}", meta.created);
            println!("Permissions:     {:o}", meta.permissions);

            // Check for duplicates
            let dups = store.find_duplicates(path)?;
            if dups.len() > 1 {
                println!("\nDuplicate copies ({}):", dups.len());
                for dup in &dups {
                    let marker = if dup == path { " ← this file" } else { "" };
                    println!("  {dup}{marker}");
                }
            }
        }
        None => {
            println!("File not found: {path}");
        }
    }

    Ok(())
}

fn cmd_duplicates(store_path: &Path) -> Result<()> {
    let store = Store::open_existing(store_path).context("failed to open store")?;
    let groups = store.find_all_duplicates()?;

    if groups.is_empty() {
        println!("No duplicates found.");
        return Ok(());
    }

    println!("Found {} duplicate group(s):\n", groups.len());

    for (i, (cid_str, paths)) in groups.iter().enumerate() {
        println!(
            "Group {} (CID: {}…):",
            i + 1,
            &cid_str[..cid_str.len().min(20)]
        );
        for path in paths {
            println!("  {path}");
        }
        println!();
    }

    Ok(())
}

fn cmd_cat(path: &str, output: Option<&std::path::Path>, store_path: &Path) -> Result<()> {
    let store = Store::open_existing(store_path).context("failed to open store")?;
    if let Some(out_path) = output {
        let size = store.extract_file(path, out_path)?;
        println!("Extracted {size} bytes to {}", out_path.display());
    } else {
        store.copy_file_to(path, std::io::stdout().lock())?;
    }
    Ok(())
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1_048_576 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1_073_741_824 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
    }
}

fn pad_size(s: &str) -> String {
    format!("{:>10}", s)
}
