use super::*;

pub(super) struct Writer<'a, 'db> {
    entries: &'a mut EntryWriter<'db>,
    inventory: Option<Inventory>,
    stats: ScanStats,
    unique: HashSet<String>,
    log: Option<fs::File>,
    log_path: PathBuf,
}

impl<'a, 'db> Writer<'a, 'db> {
    pub fn new(entries: &'a mut EntryWriter<'db>, prune: bool, root: &Path, prefix: &str) -> Self {
        let name = if prefix.is_empty() {
            "root".to_owned()
        } else {
            prefix
                .trim_start_matches('/')
                .replace(|c: char| !c.is_alphanumeric() && c != '_' && c != '-', "_")
        };
        Self {
            entries,
            inventory: prune.then(Inventory::default),
            stats: ScanStats::new(),
            unique: HashSet::new(),
            log: None,
            log_path: root.join(format!("errors_{name}.log")),
        }
    }

    pub fn accept(
        &mut self,
        op: Result<Processed>,
        on_progress: &impl Fn(&ScanProgress),
    ) -> Result<()> {
        let Processed { job, result } = match op {
            Ok(item) => item,
            Err(e) => {
                progress::log_error(&mut self.log, &self.log_path, "scan", &format!("{e:#}"));
                if self.inventory.is_some() {
                    return Err(e.context("incomplete scan, refusing to prune"));
                }
                self.stats.skipped_files += 1;
                return Ok(());
            }
        };
        if let Some(inventory) = &mut self.inventory {
            inventory.record(&job);
        } else if job.kind != Kind::Ignore {
            self.entries.check_type(&job.path, job.kind == Kind::Dir)?;
        }
        let stats = &mut self.stats;
        match result {
            Outcome::Ignore => stats.skipped_files += 1,
            Outcome::Dir(meta, attrs) => {
                self.entries.dir(&job.path, &meta, Some(attrs))?;
                stats.total_dirs += 1;
                return Ok(());
            }
            Outcome::Unchanged(size) => {
                stats.total_files += 1;
                stats.unchanged_files += 1;
                stats.total_original_bytes += size;
            }
            Outcome::File(meta, attrs, stored) => {
                let cid = cid_util::cid_from_bytes(&meta.cid)?.to_string();
                self.entries.file(&job.path, &meta, &cid, Some(attrs))?;
                if stored.new_file && self.unique.insert(cid) {
                    stats.unique_blobs += 1;
                } else {
                    stats.duplicate_files += 1;
                }
                stats.total_files += 1;
                stats.total_original_bytes += meta.original_size;
                stats.total_stored_bytes += stored.new_bytes;
            }
        }
        progress::emit_progress(job.path, stats, on_progress);
        Ok(())
    }

    pub fn finish(mut self, db: &MetadataDb, prefix: &str) -> Result<ScanStats> {
        if self.log.is_some() {
            self.stats.errors_log_path = Some(self.log_path.to_string_lossy().into_owned());
        }
        if let Some(inventory) = self.inventory {
            // Read the last committed version. Changes and removals are published together.
            for (path, is_dir) in inventory.removals(db, prefix)? {
                if is_dir {
                    self.entries.remove_dir(&path)?
                } else {
                    self.entries.remove_file(&path)?
                }
                self.stats.pruned_entries += 1;
            }
        }
        Ok(self.stats)
    }
}
