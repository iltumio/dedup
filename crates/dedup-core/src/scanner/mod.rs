use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use crate::metadata::{Attributes, EntryWriter};
use anyhow::{bail, ensure, Context, Result};
use walkdir::WalkDir;
mod archive;
mod ingestion;
mod progress;
mod rules;
#[cfg(test)]
mod tests;
mod traversal;
mod writer;

use crate::cid as cid_util;
use crate::content_store::ContentStore;
use crate::metadata::MetadataDb;
use crate::types::{
    BuiltinScanPreset, DirMetadata, FileMetadata, ScanOptions, ScanProgress, ScanRule,
    ScanRuleAction, ScanStats,
};
use ingestion::*;
use rules::*;
use traversal::*;
use writer::*;

/// Scan a directory into the archive.
///
/// Files are placed under the virtual root `/`.
/// This is a convenience wrapper around [`scan_directory_into`].
pub fn scan_directory(
    source: &Path,
    store_root: &Path,
    content_store: &ContentStore,
    metadata_db: &MetadataDb,
) -> Result<ScanStats> {
    scan_directory_into(source, "/", store_root, content_store, metadata_db, |_| {})
}

/// Scan a source directory and place its contents under `target_prefix` in
/// the virtual filesystem.
///
/// - If `target_prefix` is `"/"`, files go to `/foo.txt`, `/sub/bar.txt`, etc.
/// - If `target_prefix` is `"/photos/vacation"`, files go to
///   `/photos/vacation/foo.txt`, etc.
/// - Existing entries in the store are preserved (incremental).
/// - Duplicate content is stored only once (deduplicated).
///
/// Files that fail to read (permission denied, I/O errors, etc.) are skipped
/// and their errors are logged to `<store_root>/errors_<vdir_name>.log`.
///
/// The `on_progress` callback is invoked after each file is processed,
/// enabling real-time progress reporting.
pub fn scan_directory_into<F>(
    source: &Path,
    target_prefix: &str,
    store_root: &Path,
    content_store: &ContentStore,
    metadata_db: &MetadataDb,
    on_progress: F,
) -> Result<ScanStats>
where
    F: Fn(&ScanProgress),
{
    scan_directory_into_with_options(
        source,
        target_prefix,
        store_root,
        content_store,
        metadata_db,
        ScanOptions::default(),
        on_progress,
    )
}

pub fn scan_directory_into_with_options<F>(
    source: &Path,
    target_prefix: &str,
    store_root: &Path,
    content_store: &ContentStore,
    metadata_db: &MetadataDb,
    options: ScanOptions,
    on_progress: F,
) -> Result<ScanStats>
where
    F: Fn(&ScanProgress),
{
    scan_directory_into_with_options_and_cancellation(
        source,
        target_prefix,
        store_root,
        content_store,
        metadata_db,
        options,
        on_progress,
        || false,
    )
}

/// Scan a source directory into a target virtual path with cooperative
/// cancellation between filesystem entries.
pub fn scan_directory_into_with_cancellation<F, C>(
    source: &Path,
    target_prefix: &str,
    store_root: &Path,
    content_store: &ContentStore,
    metadata_db: &MetadataDb,
    on_progress: F,
    should_cancel: C,
) -> Result<ScanStats>
where
    F: Fn(&ScanProgress),
    C: Fn() -> bool,
{
    scan_directory_into_with_options_and_cancellation(
        source,
        target_prefix,
        store_root,
        content_store,
        metadata_db,
        ScanOptions::default(),
        on_progress,
        should_cancel,
    )
}

fn effective_workers(opt: &ScanOptions) -> usize {
    match opt.parallelism {
        Some(workers) => workers.max(1),
        None => thread::available_parallelism()
            .map(|workers| workers.get())
            .unwrap_or(1)
            .min(8),
    }
}

fn is_tiny_tree(source: &Path) -> bool {
    WalkDir::new(source).into_iter().take(64).count() < 64
}

#[allow(clippy::too_many_arguments)]
pub fn scan_directory_into_with_options_and_cancellation<F, C>(
    source: &Path,
    target_prefix: &str,
    store_root: &Path,
    content_store: &ContentStore,
    metadata_db: &MetadataDb,
    options: ScanOptions,
    on_progress: F,
    should_cancel: C,
) -> Result<ScanStats>
where
    F: Fn(&ScanProgress),
    C: Fn() -> bool,
{
    let tree = Tree::new(source, target_prefix, store_root, &options)?;
    let workers = if options.parallelism.is_none() && is_tiny_tree(&tree.source) {
        1
    } else {
        effective_workers(&options).min(32)
    };
    let processor = Processor {
        content: content_store,
        db: metadata_db,
        verify: options.verify,
    };
    metadata_db.edit(|entries| {
        entries.ensure_target(&tree.prefix)?;
        let mut writer = Writer::new(entries, options.prune_deleted, store_root, &tree.prefix);
        if workers == 1 {
            for job in tree.jobs() {
                ensure!(!should_cancel(), "scan cancelled");
                let op = processor.process(job, &should_cancel);
                if op.is_err() && should_cancel() {
                    bail!("scan cancelled")
                }
                writer.accept(op, &on_progress)?;
            }
        } else {
            run_workers(&tree, workers, &processor, &should_cancel, |op| {
                writer.accept(op, &on_progress)
            })?;
        }
        ensure!(!should_cancel(), "scan cancelled");
        writer.finish(metadata_db, &tree.prefix)
    })
}

// Workers pull directly from one lazy walk. Only the writer touches redb's
// transaction. Dropping the receiver unblocks senders on cancellation or error.
fn run_workers(
    tree: &Tree,
    workers: usize,
    processor: &Processor<'_>,
    cancel: &impl Fn() -> bool,
    mut accept: impl FnMut(Result<Processed>) -> Result<()>,
) -> Result<()> {
    let jobs = Mutex::new(tree.jobs());
    let stopped = AtomicBool::new(false);
    let stopped = &stopped;
    let jobs = &jobs;
    thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(workers * 2);
        for _ in 0..workers {
            let tx = tx.clone();
            thread::Builder::new().spawn_scoped(scope, move || {
                let cancelled = || stopped.load(Ordering::Relaxed);
                while !cancelled() {
                    let Some(job) = jobs.lock().expect("scan queue poisoned").next() else {
                        break;
                    };
                    if tx.send(processor.process(job, &cancelled)).is_err() {
                        break;
                    }
                }
            })?;
        }
        drop(tx);
        let result = loop {
            if cancel() {
                break Err(anyhow::anyhow!("scan cancelled"));
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(op) => {
                    if let Err(err) = accept(op) {
                        break Err(err);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        };
        stopped.store(true, Ordering::Relaxed);
        drop(rx);
        result
    })
}

impl crate::Store {
    /// List file and directory removals without publishing content or metadata.
    pub fn preview_prune(
        &self,
        source: &Path,
        target: &str,
        options: &ScanOptions,
    ) -> Result<Vec<(String, bool)>> {
        let tree = Tree::new(source, target, &self.root, options)?;
        let mut inventory = Inventory::default();
        for job in tree.jobs() {
            let job = job?;
            if job.kind == Kind::File {
                fs::File::open(&job.source)?;
            }
            inventory.record(&job);
        }
        inventory.removals(&self.metadata, &tree.prefix)
    }
}
