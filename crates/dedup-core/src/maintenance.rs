//! Maintenance uses current paths and every saved version as roots.
//! Only recognized, unreferenced payloads can be swept.
use crate::{
    cid,
    metadata::{validate_virtual_path, Version},
    Store,
};
use ::cid::Cid;
use anyhow::{ensure, Context, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

#[derive(Default, Debug)]
pub struct PhysicalStats {
    pub blob_bytes: u64,
    pub shared_bytes: u64,
    pub reclaimable_bytes: u64,
    pub database_bytes: u64,
}

#[derive(Debug)]
pub struct GcReport {
    pub stats: PhysicalStats,
    pub blobs: Vec<PathBuf>,
    pub manifests: Vec<String>,
}

#[derive(Default)]
struct Roots {
    // CID -> (expected uncompressed size, path count across versions)
    files: HashMap<Cid, (u64, u64)>,
}

impl Roots {
    fn add(&mut self, version: &Version) -> Result<()> {
        let mut files = HashSet::new();
        for (path, meta) in &version.tree.files {
            validate_virtual_path(path)?;
            ensure!(
                path != "/" && files.insert(path.as_str()),
                "conflicting file: {path}"
            );
            let key = cid::cid_from_bytes(&meta.cid)?;
            let (size, count) = self.files.entry(key).or_insert((meta.original_size, 0));
            ensure!(*size == meta.original_size, "different lengths for {key}");
            *count += 1;
        }
        for path in version
            .tree
            .files
            .iter()
            .map(|(p, _)| p)
            .chain(version.tree.dirs.iter().map(|(p, _)| p))
        {
            validate_virtual_path(path)?;
            for (end, _) in path.match_indices('/').skip(1) {
                ensure!(
                    !files.contains(&path[..end]),
                    "file used as a parent: {path}"
                );
            }
        }
        for (path, _) in &version.tree.dirs {
            ensure!(
                !files.contains(path.as_str()),
                "file and directory conflict: {path}"
            );
        }
        Ok(())
    }
}

impl Store {
    fn roots(&self, verify: bool, repair: bool) -> Result<Roots> {
        let current = self.metadata.current_version()?;
        let mut roots = Roots::default();
        roots.add(&current)?;
        for name in self.metadata.snapshot_names()? {
            roots
                .add(&self.metadata.version(Some(&name))?)
                .with_context(|| format!("snapshot {name}"))?;
        }
        if verify {
            for (cid, (size, _)) in &roots.files {
                self.content.referenced_blobs(cid)?;
                let actual = self
                    .content
                    .copy_to(cid, std::io::sink())
                    .with_context(|| format!("verification failed: {cid}"))?;
                ensure!(actual == *size, "wrong file length: {cid}");
            }
            self.metadata.check_index(&current.tree.files, repair)?;
        }
        Ok(roots)
    }

    /// Check every referenced file once. Rebuild the index only after successful verification.
    pub fn verify(&mut self, repair_index: bool) -> Result<usize> {
        Ok(self.roots(true, repair_index)?.files.len())
    }

    fn inventory(&self, roots: &Roots) -> Result<GcReport> {
        let mut references = HashMap::<Cid, u64>::new();
        for (cid, (_, count)) in &roots.files {
            for chunk in self.content.referenced_blobs(cid)? {
                *references.entry(chunk).or_default() += count;
            }
        }
        let mut stats = PhysicalStats::default();
        for name in ["metadata.redb", "content.redb"] {
            let path = self.root.join(name);
            if path.try_exists()? {
                stats.database_bytes += path.metadata()?.len();
            }
        }
        let mut stale = Vec::new();
        let blobs = self.root.join("blobs");
        ensure!(
            !blobs.is_symlink(),
            "cannot inventory a symlinked blob directory"
        );
        for entry in walkdir::WalkDir::new(blobs)
            .follow_links(false)
            .max_depth(3)
        {
            let entry = entry?;
            ensure!(
                !entry.file_type().is_symlink(),
                "symlink in blob tree: {}",
                entry.path().display()
            );
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(stem) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".lz4"))
            else {
                continue;
            };
            let Ok(key) = cid::cid_from_string(stem) else {
                continue;
            };
            // Protect unrelated files and alternate copies left during layout conversion.
            if key.codec() != 0x55
                || key.hash().code() != 0x1e
                || key.hash().size() != 32
                || self.content.blob_path(&key) != entry.path()
            {
                continue;
            }
            let size = entry.metadata()?.len();
            stats.blob_bytes += size;
            match references.remove(&key) {
                Some(n) if n > 1 => stats.shared_bytes += size,
                Some(_) => {}
                None => {
                    stats.reclaimable_bytes += size;
                    stale.push(entry.into_path());
                }
            }
        }
        ensure!(
            references.is_empty(),
            "missing or unrecognized referenced blobs"
        );
        let manifests = self
            .content
            .stale_manifests(&roots.files.keys().copied().collect())?;
        stale.sort();
        Ok(GcReport {
            stats,
            blobs: stale,
            manifests,
        })
    }

    pub fn physical_stats(&self) -> Result<PhysicalStats> {
        Ok(self.inventory(&self.roots(false, false)?)?.stats)
    }

    /// Exclusive store access and the redb file locks prevent concurrent scans.
    /// Drop stale manifests first. Interruption leaves only unused blobs to sweep.
    pub fn gc(&mut self, apply: bool) -> Result<GcReport> {
        let roots = self.roots(true, false)?;
        let report = self.inventory(&roots)?;
        if apply {
            self.content.forget_manifests(&report.manifests)?;
            let mut touched = HashSet::new();
            for path in &report.blobs {
                fs::remove_file(path)
                    .with_context(|| format!("failed to remove {}", path.display()))?;
                touched.insert(path.parent().unwrap().to_owned());
            }
            for directory in touched {
                crate::content_store::sync_dir(&directory)?;
            }
        }
        Ok(report)
    }
}
