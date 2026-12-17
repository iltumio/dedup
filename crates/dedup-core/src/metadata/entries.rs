use super::*;
use anyhow::ensure;

// Optional suffix: existing bincode readers still see the original metadata prefix.
// Rows written by older versions have no suffix and must be hashed once.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct Attributes {
    pub nanos: u32,
    pub permissions: u32,
}

pub(super) fn encode(meta: &impl serde::Serialize, attrs: Option<Attributes>) -> Result<Vec<u8>> {
    let mut bytes = bincode::serialize(meta)?;
    if let Some(attrs) = attrs {
        bincode::serialize_into(&mut bytes, &attrs)?;
    }
    Ok(bytes)
}

pub(super) fn attributes(meta: &impl serde::Serialize, bytes: &[u8]) -> Result<Option<Attributes>> {
    let suffix = &bytes[bincode::serialized_size(meta)? as usize..];
    if suffix.is_empty() {
        return Ok(None);
    }
    let attrs: Attributes = bincode::deserialize(suffix)?;
    ensure!(attrs.nanos < 1_000_000_000, "invalid modification time");
    Ok(Some(attrs))
}

pub(crate) struct EntryWriter<'a> {
    pub(super) paths: EntryTable<'a>,
    pub(super) dirs: EntryTable<'a>,
    index: redb::MultimapTable<'a, &'static str, &'static str>,
}

impl<'a> EntryWriter<'a> {
    pub(super) fn open(txn: &'a redb::WriteTransaction) -> Result<Self> {
        Ok(Self {
            paths: txn.open_table(PATHS_TABLE)?,
            dirs: txn.open_table(DIRS_TABLE)?,
            index: txn.open_multimap_table(CID_PATHS_TABLE)?,
        })
    }

    pub(crate) fn remove_file(&mut self, path: &str) -> Result<()> {
        if let Some(old) = self.paths.remove(path)? {
            let previous: FileMetadata = bincode::deserialize(old.value())?;
            let old_cid = crate::cid::cid_from_bytes(&previous.cid)?.to_string();
            self.index.remove(old_cid.as_str(), path)?;
        }
        Ok(())
    }

    pub(crate) fn file(
        &mut self,
        path: &str,
        meta: &FileMetadata,
        cid: &str,
        attrs: Option<Attributes>,
    ) -> Result<()> {
        self.remove_file(path)?;
        self.paths.insert(path, encode(meta, attrs)?.as_slice())?;
        self.index.insert(cid, path)?;
        Ok(())
    }

    pub(crate) fn dir(
        &mut self,
        path: &str,
        meta: &DirMetadata,
        attrs: Option<Attributes>,
    ) -> Result<()> {
        self.dirs.insert(path, encode(meta, attrs)?.as_slice())?;
        Ok(())
    }
}

impl MetadataDb {
    pub(crate) fn edit<T>(
        &self,
        action: impl FnOnce(&mut EntryWriter<'_>) -> Result<T>,
    ) -> Result<T> {
        let txn = self.db.begin_write()?;
        let result = action(&mut EntryWriter::open(&txn)?)?;
        txn.commit()?;
        Ok(result)
    }

    pub(crate) fn scanned_file(
        &self,
        path: &str,
    ) -> Result<Option<(FileMetadata, Option<Attributes>)>> {
        let txn = self.db.begin_read()?;
        let paths = txn.open_table(PATHS_TABLE)?;
        let Some(row) = paths.get(path)? else {
            return Ok(None);
        };
        let meta: FileMetadata = bincode::deserialize(row.value())?;
        let attrs = attributes(&meta, row.value())?;
        Ok(Some((meta, attrs)))
    }

    pub(crate) fn paths_in(&self, prefix: &str) -> Result<Vec<(String, bool)>> {
        let txn = self.db.begin_read()?;
        let mut result = Vec::new();
        for (def, is_dir) in [(PATHS_TABLE, false), (DIRS_TABLE, true)] {
            for row in txn.open_table(def)?.range::<&str>(prefix..)? {
                let (key, _) = row?;
                let path = key.value();
                if !path.starts_with(prefix) {
                    break;
                }
                if path != "/" {
                    result.push((path.to_owned(), is_dir));
                }
            }
        }
        Ok(result)
    }
}

impl EntryWriter<'_> {
    pub(crate) fn check_type(&self, path: &str, directory: bool) -> Result<()> {
        let conflict = if directory {
            self.paths.get(path)?.is_some()
        } else {
            is_directory(&self.paths, &self.dirs, path)?
        };
        ensure!(
            !conflict,
            "entry type changed at {path}, review scan --prune --dry-run before replacing it"
        );
        Ok(())
    }

    pub(crate) fn ensure_target(&mut self, prefix: &str) -> Result<()> {
        let mut current = String::new();
        for part in prefix.split('/').filter(|s| !s.is_empty()) {
            current.push('/');
            current.push_str(part);
            self.check_type(&current, true)?;
            if self.dirs.get(current.as_str())?.is_none() {
                self.dir(
                    &current,
                    &DirMetadata {
                        child_count: 0,
                        modified: 0,
                    },
                    None,
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn remove_dir(&mut self, path: &str) -> Result<()> {
        self.dirs.remove(path)?;
        Ok(())
    }
}

impl MetadataDb {
    /// Compare the entire reverse index, including stale paths and missing groups.
    pub(crate) fn check_index(&self, files: &[(String, FileMetadata)], repair: bool) -> Result<()> {
        let mut expected = std::collections::HashMap::with_capacity(files.len());
        for (path, meta) in files {
            expected.insert(
                path.as_str(),
                crate::cid::cid_from_bytes(&meta.cid)?.to_string(),
            );
        }
        if repair {
            let txn = self.db.begin_write()?;
            txn.delete_multimap_table(CID_PATHS_TABLE)?;
            {
                let mut index = txn.open_multimap_table(CID_PATHS_TABLE)?;
                for (path, cid) in expected {
                    index.insert(cid.as_str(), path)?;
                }
            }
            txn.commit()?;
        } else {
            let txn = self.db.begin_read()?;
            let index = txn.open_multimap_table(CID_PATHS_TABLE)?;
            for item in index.iter()? {
                let (key, values) = item?;
                for value in values {
                    let value = value?;
                    ensure!(
                        expected.remove(value.value()).as_deref() == Some(key.value()),
                        "stale duplicate index for {}, run verify --repair-index",
                        value.value()
                    );
                }
            }
            ensure!(
                expected.is_empty(),
                "missing duplicate index entries, run verify --repair-index"
            );
        }
        Ok(())
    }
}
