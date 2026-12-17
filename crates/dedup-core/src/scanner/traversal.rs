use super::*;

pub(super) struct Tree {
    pub source: PathBuf,
    pub prefix: String,
    rules: Vec<CompiledScanRule>,
    store: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Dir,
    Archive,
    Ignore,
}

pub(super) struct Job {
    pub path: String,
    pub source: PathBuf,
    pub kind: Kind,
}

impl Tree {
    pub fn new(source: &Path, target: &str, store: &Path, options: &ScanOptions) -> Result<Self> {
        let source = source
            .canonicalize()
            .context("source directory not found")?;
        ensure!(source.is_dir(), "source must be a directory");
        let store = store.canonicalize()?;
        ensure!(
            source != store && !source.starts_with(store.join("blobs")),
            "cannot scan the archive or its contents"
        );
        let target = target.trim_matches('/');
        let prefix = if target.is_empty() {
            String::new()
        } else {
            format!("/{target}")
        };
        if !prefix.is_empty() {
            crate::metadata::validate_virtual_path(&prefix)?;
        }
        Ok(Self {
            source,
            prefix,
            store,
            rules: compile_scan_rules(options)?,
        })
    }

    pub fn jobs(&self) -> impl Iterator<Item = Result<Job>> + '_ {
        let mut walk = WalkDir::new(&self.source).follow_links(false).into_iter();
        std::iter::from_fn(move || loop {
            let item = walk.next()?;
            let entry = match item {
                Ok(entry) => entry,
                Err(e) => return Some(Err(e.into())),
            };
            if entry.depth() == 0 && self.prefix.is_empty() {
                continue;
            }
            let job = self.plan(&entry);
            if entry.file_type().is_dir() && !matches!(&job, Ok(j) if j.kind==Kind::Dir) {
                walk.skip_current_dir();
            }
            return Some(job);
        })
    }

    fn plan(&self, entry: &walkdir::DirEntry) -> Result<Job> {
        let source = entry.path().to_owned();
        let relative = source.strip_prefix(&self.source)?;
        let name = relative
            .to_str()
            .with_context(|| format!("non-UTF-8 path: {}", source.display()))?;
        #[cfg(windows)]
        let converted = name.replace('\\', "/");
        #[cfg(windows)]
        let name = converted.as_str();
        let mut path = if name.is_empty() {
            self.prefix.clone()
        } else {
            format!("{}/{name}", self.prefix)
        };
        crate::metadata::validate_virtual_path(&path)?;
        let ty = entry.file_type();
        let action = if name.is_empty() {
            None
        } else {
            matching_rule(&self.rules, name).map(|rule| rule.action)
        };
        let kind = if source == self.store
            || (!ty.is_dir() && !ty.is_file())
            || action == Some(ScanRuleAction::Ignore)
        {
            Kind::Ignore
        } else if has_sibling_archive_source_for_rule(&self.source, name, &self.rules) {
            bail!("{path}: virtual path collision: .tar is reserved for archived directory")
        } else if action == Some(ScanRuleAction::Archive) {
            if ty.is_dir() {
                ensure!(
                    !self.store.starts_with(&source),
                    "cannot bundle a directory containing the archive"
                );
                path.push_str(".tar");
                Kind::Archive
            } else {
                Kind::Ignore
            }
        } else if ty.is_dir() {
            Kind::Dir
        } else {
            Kind::File
        };
        Ok(Job { path, source, kind })
    }
}

#[derive(Default)]
pub(super) struct Inventory {
    seen: HashMap<String, bool>,
    excluded: HashSet<String>,
}
impl Inventory {
    pub fn record(&mut self, job: &Job) {
        if job.kind == Kind::Ignore {
            self.excluded.insert(job.path.clone());
        } else {
            self.seen.insert(job.path.clone(), job.kind == Kind::Dir);
        }
    }
    pub fn removals(&self, db: &MetadataDb, prefix: &str) -> Result<Vec<(String, bool)>> {
        let mut paths = db.paths_in(&format!("{prefix}/"))?;
        paths.retain(|(path, is_dir)| {
            if self.seen.get(path) == Some(is_dir) {
                return false;
            }
            let mut p = path.as_str();
            while !p.is_empty() {
                if self.excluded.contains(p) {
                    return false;
                }
                p = p.rsplit_once('/').map_or("", |(parent, _)| parent);
            }
            true
        });
        Ok(paths)
    }
}
