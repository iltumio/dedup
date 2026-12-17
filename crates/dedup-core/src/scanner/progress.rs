use super::*;
use std::io::Write;
pub(super) fn emit_progress<F>(virtual_path: String, stats: &ScanStats, on_progress: &F)
where
    F: Fn(&ScanProgress),
{
    on_progress(&ScanProgress {
        files_processed: stats.total_files,
        dirs_processed: stats.total_dirs,
        bytes_processed: stats.total_original_bytes,
        bytes_stored: stats.total_stored_bytes,
        duplicates_found: stats.duplicate_files,
        skipped_files: stats.skipped_files,
        unchanged_files: stats.unchanged_files,
        current_file: virtual_path,
    });
}
pub(super) fn log_error(
    error_log: &mut Option<fs::File>,
    error_log_path: &Path,
    entry_path: &str,
    err: &str,
) {
    let file = match error_log {
        Some(file) => file,
        None => {
            let opened = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(error_log_path)
                .ok();
            match opened {
                Some(file) => {
                    *error_log = Some(file);
                    error_log.as_mut().expect("error log was just opened")
                }
                None => return,
            }
        }
    };
    let timestamp = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let _ = writeln!(file, "[{timestamp}] {entry_path}: {err}");
}
