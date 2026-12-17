use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, MutexGuard,
};

use dedup_core::{
    DirEntry, ExtensionStats, FileMetadata, ScanOptions, ScanProgress, ScanRule, ScanStats,
    StorageFormat, Store,
};
use regex::Regex;
use tauri::{AppHandle, Emitter, State};

use crate::workspace::{self, CustomScanRule, Workspace, WorkspacesConfig};

/// Shared application state holding the current store and workspaces.
#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Mutex<Option<Store>>>,
    pub store_path: Arc<Mutex<PathBuf>>,
    pub workspaces: Arc<Mutex<WorkspacesConfig>>,
    pub scan_cancelled: Arc<AtomicBool>,
    pub operation_running: Arc<AtomicBool>,
    pub migration_cancelled: Arc<AtomicBool>,
    pub migration_job: Arc<Mutex<Option<String>>>,
    pub config_path: PathBuf,
    previews: Arc<Mutex<Vec<tempfile::TempDir>>>,
}

impl AppState {
    pub fn new(config_path: PathBuf) -> Self {
        let config = WorkspacesConfig::load(&config_path).unwrap_or_default();
        let initial_store_path = config
            .active()
            .map(|w| PathBuf::from(&w.store_path))
            .unwrap_or_else(|| PathBuf::from(".store"));

        Self {
            store: Arc::new(Mutex::new(None)),
            store_path: Arc::new(Mutex::new(initial_store_path)),
            workspaces: Arc::new(Mutex::new(config)),
            scan_cancelled: Arc::new(AtomicBool::new(false)),
            operation_running: Arc::new(AtomicBool::new(false)),
            migration_cancelled: Arc::new(AtomicBool::new(false)),
            migration_job: Arc::new(Mutex::new(None)),
            config_path,
            previews: Default::default(),
        }
    }

    /// Keep filesystem I/O and mutex waits off both the UI and async executor.
    pub(crate) async fn run_blocking<T, F>(&self, operation: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(&Self) -> Result<T, String> + Send + 'static,
    {
        let state = self.clone();
        tokio::task::spawn_blocking(move || operation(&state))
            .await
            .map_err(|e| format!("Background task failed: {e}"))?
    }

    fn ensure_store(&self) -> Result<MutexGuard<'_, Option<Store>>, String> {
        let mut store = self.store.lock().map_err(|e| e.to_string())?;
        if store.is_none() {
            let path = self.store_path.lock().map_err(|e| e.to_string())?;
            if path.exists() {
                *store = Some(Store::open_existing(&path).map_err(|e| e.to_string())?);
            }
        }
        Ok(store)
    }

    fn save_config(&self) -> Result<(), String> {
        let config = self.workspaces.lock().map_err(|e| e.to_string())?;
        config.save(&self.config_path)
    }

    pub(crate) fn update_config_transactionally<F>(
        &self,
        update: F,
    ) -> Result<WorkspacesConfig, String>
    where
        F: FnOnce(&mut WorkspacesConfig) -> Result<(), String>,
    {
        let mut config = self.workspaces.lock().map_err(|e| e.to_string())?;
        let previous = config.clone();

        if let Err(e) = update(&mut config) {
            *config = previous;
            return Err(e);
        }

        if let Err(e) = config.save(&self.config_path) {
            *config = previous;
            return Err(e);
        }

        Ok(config.clone())
    }
}

#[tauri::command]
pub async fn list_dir(state: State<'_, AppState>, path: String) -> Result<Vec<DirEntry>, String> {
    state
        .run_blocking(move |state| {
            let store_guard = state.ensure_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "No store loaded. Scan a directory first.".to_string())?;

            store.list_dir(&path).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn create_dir(state: State<'_, AppState>, path: String) -> Result<(), String> {
    state
        .run_blocking(move |state| {
            let _operation = crate::migration::OperationGuard::acquire(state)?;
            let guard = state.ensure_store()?;
            let store = guard.as_ref().ok_or("No store loaded.")?;
            store.create_dir(&path).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn move_entries(
    state: State<'_, AppState>,
    sources: Vec<String>,
    destination: String,
) -> Result<(), String> {
    state
        .run_blocking(move |state| {
            let _operation = crate::migration::OperationGuard::acquire(state)?;
            let guard = state.ensure_store()?;
            let store = guard.as_ref().ok_or("No store loaded.")?;
            store
                .move_entries(&sources, &destination)
                .map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn get_file_metadata(
    state: State<'_, AppState>,
    path: String,
) -> Result<Option<FileMetadata>, String> {
    state
        .run_blocking(move |state| {
            let store_guard = state.ensure_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "No store loaded.".to_string())?;

            store.get_file(&path).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn read_file(state: State<'_, AppState>, path: String) -> Result<Vec<u8>, String> {
    state
        .run_blocking(move |state| {
            let store_guard = state.ensure_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "No store loaded.".to_string())?;

            store.read_file(&path).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn can_open_file(path: String) -> Result<Option<bool>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::file_open::can_open(std::path::Path::new(&path))
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn open_file(state: State<'_, AppState>, path: String) -> Result<(), String> {
    state
        .run_blocking(move |state| {
            let store_guard = state.ensure_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "No store loaded.".to_string())?;

            let filename = path.rsplit('/').next().unwrap_or_default();
            if filename.is_empty()
                || std::path::Path::new(filename).file_name()
                    != Some(std::ffi::OsStr::new(filename))
            {
                return Err("Invalid preview filename".into());
            }
            let dir = tempfile::Builder::new()
                .prefix("dedup-preview-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let tmp_path = dir.path().join(filename);
            store
                .extract_file(&path, &tmp_path)
                .map_err(|e| e.to_string())?;
            drop(store_guard);
            crate::file_open::launch(&tmp_path)?;
            // External viewers may read lazily. Keep private previews until app exit.
            state.previews.lock().map_err(|e| e.to_string())?.push(dir);
            Ok(())
        })
        .await
}

#[tauri::command]
pub async fn find_duplicates(
    state: State<'_, AppState>,
    path: String,
) -> Result<Vec<String>, String> {
    state
        .run_blocking(move |state| {
            let store_guard = state.ensure_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "No store loaded.".to_string())?;

            store.find_duplicates(&path).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn find_all_duplicates(
    state: State<'_, AppState>,
) -> Result<Vec<(String, Vec<String>)>, String> {
    state
        .run_blocking(move |state| {
            let store_guard = state.ensure_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "No store loaded.".to_string())?;

            store.find_all_duplicates().map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
pub async fn get_extension_stats(
    state: State<'_, AppState>,
) -> Result<Vec<ExtensionStats>, String> {
    state
        .run_blocking(move |state| {
            let store_guard = state.ensure_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "No store loaded.".to_string())?;

            store.extension_stats().map_err(|e| e.to_string())
        })
        .await
}

/// Scan a source directory into the active workspace's store.
///
/// - `source`: absolute path to the directory to scan
/// - `target_path`: virtual path to place content under (e.g. "/photos/vacation", or "/" for root)
///
/// Emits `scan-progress` events via the app handle for real-time UI updates.
/// Existing store content is preserved (incremental).
/// Runs on a background thread so the UI stays responsive.
#[tauri::command]
pub async fn scan_directory(
    app: AppHandle,
    state: State<'_, AppState>,
    source: String,
    target_path: String,
    bundle_git_dirs: Option<bool>,
    rules: Option<Vec<ScanRule>>,
) -> Result<ScanStats, String> {
    let _operation = crate::migration::OperationGuard::acquire(&state)?;
    let bundle_git_dirs = bundle_git_dirs.unwrap_or(false);
    let mut rules = rules.unwrap_or_default();
    if bundle_git_dirs {
        rules.insert(0, ScanRule::builtin(dedup_core::BuiltinScanPreset::Git));
    }
    state.scan_cancelled.store(false, Ordering::Relaxed);

    let store_path_buf = state.store_path.lock().map_err(|e| e.to_string())?.clone();
    let source_path = PathBuf::from(&source);
    let cancel_flag = Arc::clone(&state.scan_cancelled);

    // Take the store out of state (or open a fresh one).
    // redb locks the DB file, so we can't have two Store handles simultaneously.
    let store = {
        let mut store_guard = state.store.lock().map_err(|e| e.to_string())?;
        match store_guard.take() {
            Some(s) => s,
            None => Store::open(&store_path_buf).map_err(|e| e.to_string())?,
        }
    };

    // Spawn the heavy scanning work on a blocking thread
    let result = tokio::task::spawn_blocking(move || {
        let last = std::cell::Cell::new(None::<std::time::Instant>);
        let pending = std::cell::Cell::new(None);
        let stats = store
            .scan_into_with_options_and_cancellation(
                &source_path,
                &target_path,
                ScanOptions {
                    bundle_git_dirs: false,
                    rules,
                    prune_deleted: false,
                    parallelism: None,
                    ..Default::default()
                },
                |progress: &ScanProgress| {
                    if last
                        .get()
                        .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(100))
                    {
                        let _ = app.emit("scan-progress", progress);
                        last.set(Some(std::time::Instant::now()));
                        pending.set(None);
                    } else {
                        pending.set(Some(progress.clone()));
                    }
                },
                || cancel_flag.load(Ordering::Relaxed),
            )
            .map_err(|e| e.to_string());
        if let Some(progress) = pending.take() {
            let _ = app.emit("scan-progress", progress);
        }
        (store, stats)
    })
    .await
    .map_err(|e| format!("Scan task failed: {e}"))?;

    let (store, stats) = result;

    // Put the store back into state so subsequent queries work
    {
        let mut store_guard = state.store.lock().map_err(|e| e.to_string())?;
        *store_guard = Some(store);
    }
    state.scan_cancelled.store(false, Ordering::Relaxed);

    let stats = stats?;

    // Accumulate stats on the active workspace
    {
        let mut config = state.workspaces.lock().map_err(|e| e.to_string())?;
        if let Some(active_id) = config.active_workspace_id.clone() {
            if let Some(ws) = config.find_mut(&active_id) {
                ws.stats.total_files += stats.total_files;
                ws.stats.total_dirs += stats.total_dirs;
                ws.stats.unique_blobs += stats.unique_blobs;
                ws.stats.duplicate_files += stats.duplicate_files;
                ws.stats.total_original_bytes += stats.total_original_bytes;
                ws.stats.total_stored_bytes += stats.total_stored_bytes;
                ws.stats.scans_count += 1;
                ws.stats.last_scan_at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
            }
        }
    }
    state.save_config()?;

    Ok(stats)
}

#[tauri::command]
pub fn cancel_scan(state: State<'_, AppState>) -> Result<(), String> {
    state.scan_cancelled.store(true, Ordering::Relaxed);
    Ok(())
}

// ── Workspace commands ──────────────────────────────────────────────

fn validate_custom_scan_rule(rule: &CustomScanRule) -> Result<(), String> {
    if rule.label.trim().is_empty() {
        return Err("Rule label cannot be empty.".to_string());
    }
    if rule.pattern.trim().is_empty() {
        return Err("Rule regex cannot be empty.".to_string());
    }
    Regex::new(&rule.pattern)
        .map(|_| ())
        .map_err(|e| format!("Invalid regex: {e}"))
}

fn merge_custom_scan_rules(config: &mut WorkspacesConfig, rules: Vec<CustomScanRule>) {
    for rule in rules {
        if let Some(existing) = config
            .custom_scan_rules
            .iter_mut()
            .find(|existing| existing.id == rule.id)
        {
            *existing = rule;
        } else {
            config.custom_scan_rules.push(rule);
        }
    }
}

#[tauri::command]
pub fn list_workspaces(state: State<'_, AppState>) -> Result<WorkspacesConfig, String> {
    let config = state.workspaces.lock().map_err(|e| e.to_string())?;
    Ok(config.clone())
}

#[tauri::command]
pub fn list_custom_scan_rules(state: State<'_, AppState>) -> Result<Vec<CustomScanRule>, String> {
    let config = state.workspaces.lock().map_err(|e| e.to_string())?;
    Ok(config.custom_scan_rules.clone())
}

#[tauri::command]
pub fn save_custom_scan_rules(
    state: State<'_, AppState>,
    rules: Vec<CustomScanRule>,
) -> Result<Vec<CustomScanRule>, String> {
    for rule in &rules {
        validate_custom_scan_rule(rule)?;
    }

    let config = state.update_config_transactionally(|config| {
        config.custom_scan_rules = rules;
        Ok(())
    })?;
    Ok(config.custom_scan_rules)
}

#[tauri::command]
pub async fn create_workspace(
    state: State<'_, AppState>,
    label: String,
    tags: Vec<String>,
    store_path: String,
    format: Option<StorageFormat>,
) -> Result<Workspace, String> {
    state
        .run_blocking(move |state| {
            create_archive(state, label, tags, store_path, format.unwrap_or_default())
        })
        .await
}

fn create_archive(
    state: &AppState,
    label: String,
    tags: Vec<String>,
    store_path: String,
    format: StorageFormat,
) -> Result<Workspace, String> {
    let _operation = crate::migration::OperationGuard::acquire(state)?;
    let label = label.trim().to_owned();
    let store_path = store_path.trim().to_owned();
    if label.is_empty() || store_path.is_empty() {
        return Err("Choose an archive name and an empty destination folder.".into());
    }
    drop(Store::create(std::path::Path::new(&store_path), format).map_err(|e| e.to_string())?);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let ws = Workspace {
        id: workspace::generate_id(),
        label,
        tags,
        store_path,
        created_at: now,
        stats: Default::default(),
    };

    state.update_config_transactionally(|config| {
        config.workspaces.push(ws.clone());
        // Auto-activate if it's the only workspace
        if config.workspaces.len() == 1 {
            config.active_workspace_id = Some(ws.id.clone());
        }
        Ok(())
    }).map_err(|e| format!("Archive created at {}, but it could not be added to the list: {e}. Use Open existing to add it.", ws.store_path))?;
    Ok(ws)
}

#[tauri::command]
pub async fn switch_workspace(
    state: State<'_, AppState>,
    workspace_id: String,
) -> Result<Workspace, String> {
    state
        .run_blocking(move |state| {
            let _operation = crate::migration::OperationGuard::acquire(state)?;
            let ws = {
                let mut config = state.workspaces.lock().map_err(|e| e.to_string())?;
                let ws = config
                    .find(&workspace_id)
                    .cloned()
                    .ok_or_else(|| format!("Workspace not found: {workspace_id}"))?;
                config.active_workspace_id = Some(workspace_id);
                ws
            };

            state.save_config()?;

            // Close current store and switch to the new workspace's store path
            {
                let mut store_guard = state.store.lock().map_err(|e| e.to_string())?;
                let mut sp = state.store_path.lock().map_err(|e| e.to_string())?;
                *store_guard = None;
                *sp = PathBuf::from(&ws.store_path);
            }

            // Try to open the store (it may not exist yet if nothing has been scanned)
            state.ensure_store().ok();

            Ok(ws)
        })
        .await
}

#[tauri::command]
pub fn delete_workspace(state: State<'_, AppState>, workspace_id: String) -> Result<(), String> {
    {
        let mut config = state.workspaces.lock().map_err(|e| e.to_string())?;
        config.workspaces.retain(|w| w.id != workspace_id);
        if config.active_workspace_id.as_deref() == Some(&workspace_id) {
            config.active_workspace_id = config.workspaces.first().map(|w| w.id.clone());
        }
    }

    state.save_config()?;
    Ok(())
}

#[tauri::command]
pub fn export_workspaces(state: State<'_, AppState>) -> Result<String, String> {
    let config = state.workspaces.lock().map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&*config).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn import_workspaces(
    state: State<'_, AppState>,
    json: String,
) -> Result<WorkspacesConfig, String> {
    let imported: WorkspacesConfig = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    for rule in &imported.custom_scan_rules {
        validate_custom_scan_rule(rule)?;
    }

    state.update_config_transactionally(|config| {
        // Merge: add workspaces that don't already exist (by ID)
        for ws in imported.workspaces {
            if !config
                .workspaces
                .iter()
                .any(|existing| existing.id == ws.id)
            {
                config.workspaces.push(ws);
            }
        }

        merge_custom_scan_rules(config, imported.custom_scan_rules);
        Ok(())
    })
}

#[tauri::command]
pub async fn import_workspace(
    state: State<'_, AppState>,
    store_path: String,
    label: String,
) -> Result<Workspace, String> {
    state
        .run_blocking(move |state| {
            let path = PathBuf::from(&store_path);

            // If the user selected a metadata.redb file, use its parent directory
            let store_dir = if path.is_file()
                && path
                    .file_name()
                    .map(|n| n == "metadata.redb")
                    .unwrap_or(false)
            {
                path.parent()
                    .ok_or_else(|| "Cannot determine store directory from file path".to_string())?
                    .to_path_buf()
            } else {
                path
            };

            // Validate the store directory exists and has the expected structure
            let metadata_path = store_dir.join("metadata.redb");
            if !metadata_path.exists() {
                return Err(format!(
                    "Invalid store directory: metadata.redb not found in {}",
                    store_dir.display()
                ));
            }

            // Check that a workspace with this store path doesn't already exist
            let store_dir_str = store_dir.to_string_lossy().to_string();
            {
                let config = state.workspaces.lock().map_err(|e| e.to_string())?;
                if config
                    .workspaces
                    .iter()
                    .any(|w| w.store_path == store_dir_str)
                {
                    return Err("A workspace with this store path already exists.".to_string());
                }
            }

            // Open the store to compute stats
            let store = Store::open_existing(&store_dir).map_err(|e| e.to_string())?;
            let (
                total_files,
                total_dirs,
                unique_blobs,
                duplicate_files,
                total_original_bytes,
                total_stored_bytes,
            ) = store.compute_stats().map_err(|e| e.to_string())?;

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();

            let ws = Workspace {
                id: workspace::generate_id(),
                label,
                tags: vec!["imported".to_string()],
                store_path: store_dir_str,
                created_at: now,
                stats: workspace::WorkspaceStats {
                    total_files,
                    total_dirs,
                    unique_blobs,
                    duplicate_files,
                    total_original_bytes,
                    total_stored_bytes,
                    scans_count: 0,
                    last_scan_at: 0,
                },
            };

            {
                let mut config = state.workspaces.lock().map_err(|e| e.to_string())?;
                config.workspaces.push(ws.clone());
                // Auto-activate if it's the only workspace
                if config.workspaces.len() == 1 {
                    config.active_workspace_id = Some(ws.id.clone());
                }
            }

            state.save_config()?;
            Ok(ws)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_creation_initializes_requested_format_and_registers_only_valid_locations() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("config.json");
        let state = AppState::new(config_path.clone());
        for (format, version) in [(StorageFormat::Legacy, 1), (StorageFormat::Fastcdc, 3)] {
            let path = tmp.path().join(format!("archive-{version}"));
            let ws = create_archive(
                &state,
                "  Photos  ".into(),
                vec!["backup".into()],
                path.to_string_lossy().into(),
                format,
            )
            .unwrap();
            assert_eq!(ws.label, "Photos");
            let store = Store::open_existing(&path).unwrap();
            assert_eq!(store.content.format_version(), version);
            drop(store);
            let reloaded = AppState::new(config_path.clone());
            assert!(reloaded
                .workspaces
                .lock()
                .unwrap()
                .workspaces
                .iter()
                .any(|saved| saved.id == ws.id));
            let before = std::fs::read(&config_path).unwrap();
            assert!(create_archive(
                &state,
                "Other".into(),
                vec![],
                ws.store_path,
                StorageFormat::Fastcdc
            )
            .is_err());
            assert_eq!(std::fs::read(&config_path).unwrap(), before);
        }
        assert_eq!(state.workspaces.lock().unwrap().workspaces.len(), 2);
        let first = state.workspaces.lock().unwrap().workspaces[0].id.clone();
        assert_eq!(
            state
                .workspaces
                .lock()
                .unwrap()
                .active_workspace_id
                .as_deref(),
            Some(first.as_str())
        );
    }

    #[test]
    fn failed_registration_keeps_a_valid_archive_and_restores_configuration() {
        let tmp = tempfile::tempdir().unwrap();
        let config_dir = tmp.path().join("config-directory");
        std::fs::create_dir(&config_dir).unwrap();
        let state = AppState::new(config_dir);
        let archive = tmp.path().join("archive");
        let error = create_archive(
            &state,
            "Photos".into(),
            vec![],
            archive.to_string_lossy().into(),
            StorageFormat::Legacy,
        )
        .unwrap_err();
        assert!(error.contains("Open existing"));
        assert!(state.workspaces.lock().unwrap().workspaces.is_empty());
        assert!(state
            .workspaces
            .lock()
            .unwrap()
            .active_workspace_id
            .is_none());
        assert_eq!(
            Store::open_existing(&archive)
                .unwrap()
                .content
                .format_version(),
            1
        );
    }

    #[test]
    fn store_commands_do_not_block_ipc_dispatch() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use tauri::{ipc::CallbackFn, test, webview::InvokeRequest, Manager};

        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::new(tmp.path().join("workspaces.json"));
        *state.store_path.lock().unwrap() = tmp.path().join("missing-store");
        state.workspaces.lock().unwrap().workspaces.push(Workspace {
            id: "test".into(),
            label: "Test".into(),
            tags: vec![],
            store_path: tmp.path().join("missing-store").to_string_lossy().into(),
            created_at: 0,
            stats: Default::default(),
        });
        let import_path = tmp.path().join("import-store");
        drop(Store::open(&import_path).unwrap());
        let app = test::mock_builder()
            .manage(state)
            .invoke_handler(tauri::generate_handler![
                list_dir,
                get_file_metadata,
                read_file,
                open_file,
                find_duplicates,
                find_all_duplicates,
                get_extension_stats,
                switch_workspace,
                import_workspace,
            ])
            .build(test::mock_context(test::noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();

        for command in [
            "list_dir",
            "get_file_metadata",
            "read_file",
            "open_file",
            "find_duplicates",
            "find_all_duplicates",
            "get_extension_stats",
            "switch_workspace",
            "import_workspace",
        ] {
            // Hold the actual store lock until IPC dispatch yields. The timeout
            // releases it even on the broken synchronous path, avoiding a hang.
            let (ready_tx, ready_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let handle = app.handle().clone();
            let holder = std::thread::spawn(move || {
                let state = handle.state::<AppState>();
                if command == "import_workspace" {
                    let _guard = state.workspaces.lock().unwrap();
                    ready_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(2)).is_ok()
                } else {
                    let _guard = state.store.lock().unwrap();
                    ready_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(2)).is_ok()
                }
            });
            ready_rx.recv().unwrap();
            let (response_tx, response_rx) = mpsc::channel();
            let start = Instant::now();
            window.as_ref().clone().on_message(
                InvokeRequest {
                    cmd: command.into(),
                    callback: CallbackFn(0),
                    error: CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: serde_json::json!({
                        "path": "/", "workspaceId": "test",
                        "storePath": import_path, "label": "Imported"
                    })
                    .into(),
                    headers: Default::default(),
                    invoke_key: test::INVOKE_KEY.into(),
                },
                Box::new(move |_, _, response, _, _| {
                    response_tx.send(response).unwrap();
                }),
            );
            let elapsed = start.elapsed();
            let _ = release_tx.send(());
            let dispatched_before_release = holder.join().unwrap();
            let response = response_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if command == "switch_workspace" || command == "import_workspace" {
                assert!(matches!(response, tauri::ipc::InvokeResponse::Ok(_)));
            } else {
                let tauri::ipc::InvokeResponse::Err(error) = response else {
                    panic!("expected a missing store error from {command}");
                };
                assert!(error.0.as_str().unwrap().contains("No store loaded"));
            }
            eprintln!("{command}: IPC dispatch took {elapsed:?}");
            assert!(
                dispatched_before_release,
                "{command} blocked IPC dispatch while waiting for the store ({elapsed:?})"
            );
        }

        // A worker must update the shared cache/config, not a detached copy.
        let state = app.state::<AppState>();
        assert_eq!(
            state
                .workspaces
                .lock()
                .unwrap()
                .active_workspace_id
                .as_deref(),
            Some("test")
        );
        assert_eq!(state.workspaces.lock().unwrap().workspaces.len(), 2);
        *state.store_path.lock().unwrap() = import_path;
        let response = test::get_ipc_response(
            &window,
            InvokeRequest {
                cmd: "list_dir".into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body: serde_json::json!({ "path": "/" }).into(),
                headers: Default::default(),
                invoke_key: test::INVOKE_KEY.into(),
            },
        )
        .unwrap();
        assert!(response.deserialize::<Vec<DirEntry>>().unwrap().is_empty());
        assert!(state.store.lock().unwrap().is_some());
    }

    fn custom_rule(id: &str, label: &str, pattern: &str) -> CustomScanRule {
        CustomScanRule {
            id: id.to_string(),
            label: label.to_string(),
            pattern: pattern.to_string(),
            action: workspace::CustomScanRuleAction::Ignore,
            enabled: true,
        }
    }

    #[test]
    fn merge_custom_scan_rules_replaces_existing_rules_by_id_and_appends_new_rules() {
        let mut config = WorkspacesConfig {
            pending_migrations: Vec::new(),
            workspaces: Vec::new(),
            active_workspace_id: None,
            custom_scan_rules: vec![
                custom_rule("keep", "Keep", "keep"),
                custom_rule("replace", "Old", "old"),
            ],
        };

        merge_custom_scan_rules(
            &mut config,
            vec![
                custom_rule("replace", "New", "new"),
                custom_rule("append", "Append", "append"),
            ],
        );

        assert_eq!(config.custom_scan_rules.len(), 3);
        assert_eq!(config.custom_scan_rules[0].id, "keep");
        assert_eq!(config.custom_scan_rules[1].id, "replace");
        assert_eq!(config.custom_scan_rules[1].label, "New");
        assert_eq!(config.custom_scan_rules[1].pattern, "new");
        assert_eq!(config.custom_scan_rules[2].id, "append");
    }

    #[test]
    fn transactional_config_update_restores_previous_rules_when_save_fails() {
        let config_dir =
            std::env::temp_dir().join(format!("dedup-config-dir-{}", workspace::generate_id()));
        std::fs::create_dir_all(&config_dir).expect("test config directory should be created");

        let state = AppState::new(config_dir.clone());
        {
            let mut config = state
                .workspaces
                .lock()
                .expect("workspace lock should be available");
            config.custom_scan_rules = vec![custom_rule("old", "Old", "old")];
        }

        let result = state.update_config_transactionally(|config| {
            config.custom_scan_rules = vec![custom_rule("new", "New", "new")];
            Ok(())
        });

        assert!(result.is_err());
        let config = state
            .workspaces
            .lock()
            .expect("workspace lock should be available");
        assert_eq!(config.custom_scan_rules.len(), 1);
        assert_eq!(config.custom_scan_rules[0].id, "old");

        std::fs::remove_dir_all(config_dir).expect("test config directory should be removed");
    }
}
