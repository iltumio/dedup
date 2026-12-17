use super::*;
use crate::content_store::{hash_cid, StoredContent};
use archive::{build_directory_archive, CancellableReader};
use std::io::Seek;

pub(super) struct Processor<'a> {
    pub content: &'a ContentStore,
    pub db: &'a MetadataDb,
    pub verify: bool,
}

pub(super) struct Processed {
    pub job: Job,
    pub result: Outcome,
}

pub(super) enum Outcome {
    Ignore,
    Dir(DirMetadata, Attributes),
    Unchanged(u64),
    File(FileMetadata, Attributes, StoredContent),
}

impl Processor<'_> {
    pub fn process(&self, job: Result<Job>, cancel: &impl Fn() -> bool) -> Result<Processed> {
        let job = job?;
        let result = self
            .ingest(&job, cancel)
            .with_context(|| job.path.clone())?;
        Ok(Processed { job, result })
    }

    fn ingest(&self, job: &Job, cancel: &impl Fn() -> bool) -> Result<Outcome> {
        if job.kind == Kind::Ignore {
            return Ok(Outcome::Ignore);
        }
        let meta = fs::symlink_metadata(&job.source)?;
        ensure!(
            if job.kind == Kind::File {
                meta.is_file()
            } else {
                meta.is_dir()
            },
            "source type changed during scan"
        );
        let (modified, nanos) = timestamp(meta.modified()?);
        let mut attrs = Attributes {
            nanos,
            permissions: permissions(&meta),
        };
        if job.kind == Kind::Dir {
            return Ok(Outcome::Dir(
                DirMetadata {
                    child_count: 0,
                    modified,
                },
                attrs,
            ));
        }
        let mut file = if job.kind == Kind::Archive {
            attrs.permissions = 0o644;
            let name = job
                .source
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid directory name")?;
            build_directory_archive(name, &job.source, cancel)?
        } else {
            if !self.verify {
                if let Some((existing, Some(old))) =
                    unchanged_file_metadata(self.db, self.content, &job.path, meta.len(), modified)
                {
                    if attrs == old {
                        return Ok(Outcome::Unchanged(existing.original_size));
                    }
                }
            }
            fs::File::open(&job.source)?
        };
        let size = file.metadata()?.len();
        let (cid, stored, original_size) = if let Some(profile) = self.content.chunking_profile() {
            self.content
                .ingest_chunks(CancellableReader::new(&mut file, cancel), profile, None)?
        } else {
            // The whole-file layout needs the CID before it can publish.
            let mut hash = blake3::Hasher::new();
            let bytes = std::io::copy(&mut CancellableReader::new(&mut file, cancel), &mut hash)?;
            let cid = hash_cid(&hash)?;
            file.rewind()?;
            (
                cid,
                self.content
                    .ingest_legacy(&cid, CancellableReader::new(&mut file, cancel))?,
                bytes,
            )
        };
        let after = fs::symlink_metadata(&job.source)?;
        ensure!(
            original_size == size
                && meta.modified()? == after.modified()?
                && meta.len() == after.len()
                && after.file_type() == meta.file_type(),
            "source changed during scan"
        );
        Ok(Outcome::File(
            FileMetadata {
                cid: cid.to_bytes(),
                original_size,
                compressed_size: stored.compressed_size,
                modified,
                created: meta.created().map(|t| timestamp(t).0).unwrap_or_default(),
                permissions: attrs.permissions,
            },
            attrs,
            stored,
        ))
    }
}

fn timestamp(t: std::time::SystemTime) -> (i64, u32) {
    let nanos = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i128)
        .unwrap_or_else(|e| -(e.duration().as_nanos() as i128));
    (
        nanos.div_euclid(1_000_000_000) as i64,
        nanos.rem_euclid(1_000_000_000) as u32,
    )
}
#[cfg(unix)]
fn permissions(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode()
}
#[cfg(not(unix))]
fn permissions(meta: &fs::Metadata) -> u32 {
    if meta.is_dir() {
        0o755
    } else {
        0o644
    }
}

pub(super) fn unchanged_file_metadata(
    db: &MetadataDb,
    content: &ContentStore,
    path: &str,
    size: u64,
    modified: i64,
) -> Option<(FileMetadata, Option<Attributes>)> {
    let (meta, attrs) = db.scanned_file(path).ok()??;
    if meta.original_size != size
        || meta.modified != modified
        || !content.exists(&cid_util::cid_from_bytes(&meta.cid).ok()?)
    {
        return None;
    }
    Some((meta, attrs))
}
