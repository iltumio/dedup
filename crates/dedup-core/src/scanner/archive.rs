use super::*;
use std::io::{self, Read, Seek};
struct DirectoryArchiveEntry {
    archive_path: String,
    source_path: PathBuf,
    is_dir: bool,
}

pub(super) struct CancellableReader<'a, R, C> {
    inner: R,
    should_cancel: &'a C,
}

impl<'a, R, C> CancellableReader<'a, R, C> {
    pub(super) fn new(inner: R, should_cancel: &'a C) -> Self {
        Self {
            inner,
            should_cancel,
        }
    }
}

impl<R, C> Read for CancellableReader<'_, R, C>
where
    R: Read,
    C: Fn() -> bool,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.should_cancel)() {
            return Err(io::Error::other("scan cancelled"));
        }

        self.inner.read(buf)
    }
}

pub(super) fn build_directory_archive<C>(
    archive_root_name: &str,
    dir: &Path,
    should_cancel: &C,
) -> Result<fs::File>
where
    C: Fn() -> bool,
{
    let mut entries = Vec::new();

    for entry in WalkDir::new(dir).follow_links(false).min_depth(1) {
        if should_cancel() {
            bail!("scan cancelled");
        }

        let entry = entry.with_context(|| {
            format!(
                "failed to read directory archive entry under {}",
                dir.display()
            )
        })?;
        let file_type = entry.file_type();

        if !file_type.is_file() && !file_type.is_dir() {
            continue;
        }

        let relative = entry.path().strip_prefix(dir).with_context(|| {
            format!(
                "failed to compute directory archive path for {}",
                entry.path().display()
            )
        })?;
        entries.push(DirectoryArchiveEntry {
            archive_path: archive_relative_path(archive_root_name, relative)?,
            source_path: entry.path().to_path_buf(),
            is_dir: file_type.is_dir(),
        });
    }

    entries.sort_by(|left, right| left.archive_path.cmp(&right.archive_path));

    let mut archive = tar::Builder::new(tempfile::tempfile()?);
    if entries.is_empty() {
        if should_cancel() {
            bail!("scan cancelled");
        }

        let mut header = deterministic_tar_header(0, 0o755, tar::EntryType::Directory)?;
        archive
            .append_data(&mut header, Path::new(archive_root_name), io::empty())
            .with_context(|| format!("failed to append archive dir: {archive_root_name}"))?;
    }

    for entry in entries {
        if should_cancel() {
            bail!("scan cancelled");
        }

        if entry.is_dir {
            let mut header = deterministic_tar_header(0, 0o755, tar::EntryType::Directory)?;
            archive
                .append_data(&mut header, Path::new(&entry.archive_path), io::empty())
                .with_context(|| format!("failed to append archive dir: {}", entry.archive_path))?;
        } else {
            let file = fs::File::open(&entry.source_path).with_context(|| {
                format!(
                    "failed to open directory archive file: {}",
                    entry.source_path.display()
                )
            })?;
            let before = file.metadata().with_context(|| {
                format!(
                    "failed to read directory archive file metadata: {}",
                    entry.source_path.display()
                )
            })?;
            let file_size = before.len();

            if should_cancel() {
                bail!("scan cancelled");
            }

            let mut header = deterministic_tar_header(file_size, 0o644, tar::EntryType::Regular)?;
            let mut reader = CancellableReader::new(&file, should_cancel).take(file_size);
            archive
                .append_data(&mut header, Path::new(&entry.archive_path), &mut reader)
                .with_context(|| {
                    format!("failed to append archive file: {}", entry.archive_path)
                })?;
            let after = file.metadata()?;
            ensure!(
                reader.limit() == 0
                    && after.len() == file_size
                    && after.modified()? == before.modified()?,
                "file changed while bundling: {}",
                entry.archive_path
            );
        }
    }

    let mut output = archive
        .into_inner()
        .context("failed to finish directory archive")?;
    output.rewind()?;
    Ok(output)
}

fn archive_relative_path(archive_root_name: &str, relative: &Path) -> Result<String> {
    let mut parts = vec![archive_root_name.to_string()];
    for component in relative.components() {
        parts.push(
            component
                .as_os_str()
                .to_str()
                .context("non-UTF-8 archive name")?
                .to_owned(),
        );
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
pub(super) fn is_scan_cancelled_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.to_string() == "scan cancelled")
}

fn deterministic_tar_header(
    size: u64,
    mode: u32,
    entry_type: tar::EntryType,
) -> Result<tar::Header> {
    let mut header = tar::Header::new_gnu();
    header.set_size(size);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_username("")?;
    header.set_groupname("")?;
    header.set_entry_type(entry_type);
    Ok(header)
}
