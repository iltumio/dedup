//! Verified extraction into a fresh destination. Stage the complete tree before publishing.
use crate::{
    metadata::{validate_virtual_path, Attributes},
    Store,
};
use anyhow::{ensure, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

fn apply(path: &Path, modified: i64, attrs: Option<Attributes>, mode: Option<u32>) -> Result<()> {
    let nanos = attrs.map_or(0, |a| a.nanos);
    ensure!(nanos < 1_000_000_000, "invalid modification time");
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(modified, nanos))?;
    #[cfg(unix)]
    if let Some(mode) = mode.or_else(|| attrs.map(|a| a.permissions)) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

fn relative_path(relative: &str) -> Result<PathBuf> {
    let mut result = PathBuf::new();
    for component in relative.split('/') {
        ensure!(
            !component.is_empty()
                && component != "."
                && component != ".."
                && !component.contains('\0'),
            "invalid archive path"
        );
        #[cfg(windows)]
        ensure!(
            !component.contains(['\\', ':']) && !component.ends_with(['.', ' ']),
            "unsupported Windows filename"
        );
        result.push(component);
    }
    Ok(result)
}

impl Store {
    /// Restore a file or a directory from the current tree or a named snapshot.
    pub fn restore(&self, path: &str, output: &Path, snapshot: Option<&str>) -> Result<u64> {
        validate_virtual_path(path)?;
        ensure!(
            !output.try_exists()? && !output.is_symlink(),
            "destination already exists"
        );
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let version = self.metadata.version(snapshot)?;
        let temp = tempfile::Builder::new()
            .prefix(".dedup-restore-")
            .tempdir_in(parent)?;
        let root = temp.path().join("tree");
        let prefix = format!("{}/", path.trim_end_matches('/'));
        let is_file = version.tree.files.iter().any(|(p, _)| p == path);
        let mut found = path == "/";
        let mut dirs = Vec::new();
        if !is_file {
            fs::create_dir(&root)?;
            for (p, dir) in &version.tree.dirs {
                let target = if p == path {
                    root.clone()
                } else if let Some(rel) = p.strip_prefix(&prefix) {
                    root.join(relative_path(rel)?)
                } else {
                    continue;
                };
                fs::create_dir_all(&target)?;
                dirs.push((target, dir.modified, version.attrs.get(p).copied()));
                found = true;
            }
        }
        let mut count = 0;
        for (p, file) in &version.tree.files {
            let target = if p == path {
                root.clone()
            } else if let Some(rel) = p.strip_prefix(&prefix) {
                ensure!(!is_file, "file and directory conflict: {path}");
                root.join(relative_path(rel)?)
            } else {
                continue;
            };
            fs::create_dir_all(target.parent().context("missing parent")?)?;
            let mut out = fs::File::create_new(&target)?;
            self.copy_metadata_to(file, &mut out)
                .with_context(|| format!("cannot restore {p}"))?;
            out.sync_all()?;
            drop(out);
            apply(
                &target,
                file.modified,
                version.attrs.get(p).copied(),
                Some(file.permissions),
            )?;
            count += 1;
            found = true;
        }
        ensure!(found, "archive path not found: {path}");
        for (target, modified, attrs) in dirs.into_iter().rev() {
            apply(&target, modified, attrs, None)?;
        }
        ensure!(
            !output.try_exists()? && !output.is_symlink(),
            "destination already exists"
        );
        fs::rename(root, output)?;
        Ok(count)
    }
}
