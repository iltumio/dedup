use super::*;
use anyhow::ensure;
use std::collections::BTreeMap;

const VERSIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("snapshots_v1");

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Version {
    pub tree: MetadataSnapshot,
    pub attrs: BTreeMap<String, Attributes>,
}

impl MetadataDb {
    pub(crate) fn current_version(&self) -> Result<Version> {
        let txn = self.db.begin_read()?;
        let mut tree = MetadataSnapshot {
            files: Vec::new(),
            dirs: Vec::new(),
        };
        let mut attrs = BTreeMap::new();
        for row in txn.open_table(PATHS_TABLE)?.iter()? {
            let (path, bytes) = row?;
            let meta = bincode::deserialize::<FileMetadata>(bytes.value())?;
            if let Some(extra) = entries::attributes(&meta, bytes.value())? {
                attrs.insert(path.value().to_owned(), extra);
            }
            tree.files.push((path.value().to_owned(), meta));
        }
        for row in txn.open_table(DIRS_TABLE)?.iter()? {
            let (path, bytes) = row?;
            let meta = bincode::deserialize::<DirMetadata>(bytes.value())?;
            if let Some(extra) = entries::attributes(&meta, bytes.value())? {
                attrs.insert(path.value().to_owned(), extra);
            }
            tree.dirs.push((path.value().to_owned(), meta));
        }
        Ok(Version { tree, attrs })
    }

    pub fn snapshot_names(&self) -> Result<Vec<String>> {
        let txn = self.db.begin_read()?;
        let table = match txn.open_table(VERSIONS) {
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            other => other?,
        };
        let mut names = Vec::new();
        for row in table.iter()? {
            names.push(row?.0.value().to_owned());
        }
        Ok(names)
    }

    pub(crate) fn version(&self, name: Option<&str>) -> Result<Version> {
        let Some(name) = name else {
            return self.current_version();
        };
        let txn = self.db.begin_read()?;
        let table = txn
            .open_table(VERSIONS)
            .context("cannot open snapshot catalog")?;
        let row = table
            .get(name)?
            .with_context(|| format!("snapshot not found: {name}"))?;
        bincode::deserialize(row.value()).context("invalid snapshot")
    }

    pub fn create_snapshot(&self, name: &str) -> Result<()> {
        ensure!(
            !name.trim().is_empty() && !name.chars().any(char::is_control),
            "invalid snapshot name"
        );
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(VERSIONS)?;
            ensure!(
                table.get(name)?.is_none(),
                "snapshot already exists: {name}"
            );
            let version = self.current_version()?;
            table.insert(name, bincode::serialize(&version)?.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn delete_snapshot(&self, name: &str) -> Result<()> {
        let txn = self.db.begin_write()?;
        ensure!(
            txn.open_table(VERSIONS)?.remove(name)?.is_some(),
            "snapshot not found: {name}"
        );
        txn.commit()?;
        Ok(())
    }
}

impl MetadataDb {
    /// Resuming after the last metadata commit may republish the same snapshot.
    pub(crate) fn import_snapshot(&self, name: &str, version: &Version) -> Result<()> {
        let txn = self.db.begin_write()?;
        txn.open_table(VERSIONS)?
            .insert(name, bincode::serialize(version)?.as_slice())?;
        txn.commit()?;
        Ok(())
    }
}
