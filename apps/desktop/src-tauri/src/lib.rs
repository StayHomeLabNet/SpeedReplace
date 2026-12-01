mod updates;

use serde::{Deserialize, Serialize};
use speedreplace_core::{
    ApplyRequest, OperationManifest, OperationProgress, ReplacementRule, RuleValidation,
    ScanRequest, ScanResult, UndoPreview, UndoRequest,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
struct OperationControls(Mutex<HashMap<String, Arc<AtomicBool>>>);

#[derive(Default)]
struct AllowedTargets(Mutex<HashSet<PathBuf>>);

#[derive(Default)]
struct LatestScan(Mutex<Option<ScanResult>>);

#[derive(Default)]
struct OperationSync {
    active_mutations: AtomicUsize,
    history_lock: Mutex<()>,
}

struct JobGuard<'a> {
    controls: &'a Mutex<HashMap<String, Arc<AtomicBool>>>,
    job_id: String,
}

impl<'a> JobGuard<'a> {
    fn register(
        controls: &'a Mutex<HashMap<String, Arc<AtomicBool>>>,
        job_id: String,
    ) -> Result<(Self, Arc<AtomicBool>), String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut items = controls.lock().map_err(user_error)?;
        if items.contains_key(&job_id) {
            return Err("duplicate operation job ID".into());
        }
        items.insert(job_id.clone(), cancelled.clone());
        Ok((Self { controls, job_id }, cancelled))
    }
}

impl Drop for JobGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut items) = self.controls.lock() {
            items.remove(&self.job_id);
        }
    }
}

struct MutationGuard<'a> {
    sync: &'a OperationSync,
}

impl<'a> MutationGuard<'a> {
    fn try_acquire(sync: &'a OperationSync) -> Result<Self, String> {
        let _guard = sync.history_lock.lock().map_err(user_error)?;
        if sync
            .active_mutations
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("another replacement or undo operation is already running".into());
        }
        Ok(Self { sync })
    }
}

impl Drop for MutationGuard<'_> {
    fn drop(&mut self) {
        self.sync.active_mutations.store(0, Ordering::Release);
    }
}

impl OperationSync {
    fn lock_when_idle(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        let guard = self.history_lock.lock().map_err(user_error)?;
        if self.active_mutations.load(Ordering::Acquire) > 0 {
            return Err("cannot access recovery or undo while an operation is running".into());
        }
        Ok(guard)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgressEvent {
    job_id: String,
    progress: OperationProgress,
}

fn user_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn backup_root(app: &tauri::AppHandle) -> Result<String, String> {
    app.path()
        .app_data_dir()
        .map(|path| path.join("backups").to_string_lossy().into_owned())
        .map_err(user_error)
}

fn normalize_target_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn authorize_paths(allowed: &AllowedTargets, paths: &[PathBuf]) -> Result<(), String> {
    let mut guard = allowed.0.lock().map_err(user_error)?;
    for path in paths {
        guard.insert(path.clone());
        guard.insert(normalize_target_path(path));
    }
    Ok(())
}

fn is_path_authorized(allowed_roots: &HashSet<PathBuf>, candidate: &Path) -> bool {
    let normalized = normalize_target_path(candidate);
    allowed_roots.iter().any(|root| {
        candidate == root
            || normalized == *root
            || candidate.starts_with(root)
            || normalized.starts_with(root)
    })
}

fn ensure_request_authorized(
    allowed: &AllowedTargets,
    request: &ScanRequest,
) -> Result<(), String> {
    if request.targets.is_empty() {
        return Err("at least one target is required".into());
    }
    let guard = allowed.0.lock().map_err(user_error)?;
    for target in &request.targets {
        if !is_path_authorized(&guard, Path::new(target)) {
            return Err(format!(
                "target path was not authorized by user selection: {target}"
            ));
        }
    }
    for path in request.encoding_overrides.keys() {
        if !is_path_authorized(&guard, Path::new(path)) {
            return Err(format!(
                "encoding override path is outside selected targets: {path}"
            ));
        }
    }
    Ok(())
}

#[tauri::command]
async fn pick_targets(
    app: tauri::AppHandle,
    allowed: State<'_, AllowedTargets>,
    directory: bool,
) -> Result<Vec<String>, String> {
    let app_for_dialog = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        if directory {
            app_for_dialog.dialog().file().blocking_pick_folders()
        } else {
            app_for_dialog.dialog().file().blocking_pick_files()
        }
    })
    .await
    .map_err(user_error)?;

    let Some(file_paths) = picked else {
        return Ok(vec![]);
    };
    let mut paths = Vec::with_capacity(file_paths.len());
    for item in file_paths {
        paths.push(item.into_path().map_err(user_error)?);
    }
    authorize_paths(&allowed, &paths)?;
    Ok(paths
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect())
}

#[tauri::command]
fn validate_rules(rules: Vec<ReplacementRule>) -> Vec<RuleValidation> {
    speedreplace_core::validate_rules(&rules)
}

#[tauri::command]
async fn scan_files(
    app: tauri::AppHandle,
    controls: State<'_, OperationControls>,
    allowed: State<'_, AllowedTargets>,
    latest_scan: State<'_, LatestScan>,
    job_id: String,
    request: ScanRequest,
) -> Result<ScanResult, String> {
    ensure_request_authorized(&allowed, &request)?;
    let (_job_guard, cancelled) = JobGuard::register(&controls.0, job_id.clone())?;
    let app_for_progress = app.clone();
    let event_job_id = job_id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        speedreplace_core::scan_with_progress(request, &cancelled, |progress| {
            let _ = app_for_progress.emit(
                "operation-progress",
                ProgressEvent {
                    job_id: event_job_id.clone(),
                    progress,
                },
            );
        })
    })
    .await
    .map_err(user_error)?;
    let scan = result.map_err(user_error)?;
    *latest_scan.0.lock().map_err(user_error)? = Some(scan.clone());
    Ok(scan)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyCommandRequest {
    scan_id: String,
    #[serde(default)]
    selected_paths: Vec<String>,
    #[serde(default)]
    selected_hunks: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    backup_retention: Option<usize>,
}

#[tauri::command]
async fn apply_changes(
    app: tauri::AppHandle,
    controls: State<'_, OperationControls>,
    allowed: State<'_, AllowedTargets>,
    latest_scan: State<'_, LatestScan>,
    sync: State<'_, OperationSync>,
    job_id: String,
    request: ApplyCommandRequest,
) -> Result<OperationManifest, String> {
    let _mutation = MutationGuard::try_acquire(&sync)?;
    let scan = {
        let guard = latest_scan.0.lock().map_err(user_error)?;
        match guard.as_ref() {
            Some(stored) if stored.id == request.scan_id => stored.clone(),
            _ => return Err("scan preview is missing or stale; please rescan".into()),
        }
    };
    ensure_request_authorized(&allowed, &scan.request)?;
    let apply_request = ApplyRequest {
        scan,
        selected_paths: request.selected_paths,
        selected_hunks: request.selected_hunks,
        backup_root: backup_root(&app)?,
        backup_retention: request.backup_retention,
    };
    let (_job_guard, cancelled) = JobGuard::register(&controls.0, job_id.clone())?;
    let app_for_progress = app.clone();
    let event_job_id = job_id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        speedreplace_core::apply_with_progress(apply_request, &cancelled, |progress| {
            let _ = app_for_progress.emit(
                "operation-progress",
                ProgressEvent {
                    job_id: event_job_id.clone(),
                    progress,
                },
            );
        })
    })
    .await
    .map_err(user_error)?;

    if matches!(result, Ok(_) | Err(speedreplace_core::Error::Cancelled))
        && let Ok(mut guard) = latest_scan.0.lock()
        && guard
            .as_ref()
            .is_some_and(|stored| stored.id == request.scan_id)
    {
        *guard = None;
    }
    result.map_err(user_error)
}

#[tauri::command]
fn cancel_operation(controls: State<'_, OperationControls>, job_id: String) -> bool {
    controls
        .0
        .lock()
        .ok()
        .and_then(|items| items.get(&job_id).cloned())
        .is_some_and(|cancelled| {
            cancelled.store(true, Ordering::Relaxed);
            true
        })
}

#[tauri::command]
async fn list_operations(app: tauri::AppHandle) -> Result<Vec<OperationManifest>, String> {
    let root = backup_root(&app)?;
    tauri::async_runtime::spawn_blocking(move || speedreplace_core::list_operations(&root))
        .await
        .map_err(user_error)?
        .map_err(user_error)
}

#[tauri::command]
fn recover_operations(
    app: tauri::AppHandle,
    sync: State<'_, OperationSync>,
) -> Result<Vec<OperationManifest>, String> {
    let _guard = sync.lock_when_idle()?;
    let root = backup_root(&app)?;
    speedreplace_core::recover_interrupted_operations(&root).map_err(user_error)
}

#[tauri::command]
async fn get_undo_preview(
    app: tauri::AppHandle,
    sync: State<'_, OperationSync>,
    operation_id: String,
) -> Result<UndoPreview, String> {
    let _mutation = MutationGuard::try_acquire(&sync)?;
    let root = backup_root(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        speedreplace_core::undo_preview(&root, &operation_id)
    })
    .await
    .map_err(user_error)?
    .map_err(user_error)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UndoCommandRequest {
    operation_id: String,
    #[serde(default)]
    selected_paths: Vec<String>,
    #[serde(default)]
    overwrite_conflicts: bool,
}

#[tauri::command]
async fn undo_operation(
    app: tauri::AppHandle,
    sync: State<'_, OperationSync>,
    request: UndoCommandRequest,
) -> Result<OperationManifest, String> {
    let _mutation = MutationGuard::try_acquire(&sync)?;
    let request = UndoRequest {
        backup_root: backup_root(&app)?,
        operation_id: request.operation_id,
        selected_paths: request.selected_paths,
        overwrite_conflicts: request.overwrite_conflicts,
    };
    tauri::async_runtime::spawn_blocking(move || speedreplace_core::undo(request))
        .await
        .map_err(user_error)?
        .map_err(user_error)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .manage(OperationControls::default())
        .manage(AllowedTargets::default())
        .manage(LatestScan::default())
        .manage(OperationSync::default())
        .manage(updates::UpdateManagerState::default())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event
                && let Some(allowed) = window.try_state::<AllowedTargets>()
            {
                let _ = authorize_paths(&allowed, paths);
            }
        })
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            pick_targets,
            validate_rules,
            scan_files,
            apply_changes,
            list_operations,
            recover_operations,
            get_undo_preview,
            undo_operation,
            cancel_operation,
            updates::check_app_updates,
            updates::download_app_update,
            updates::cancel_app_update_download,
            updates::apply_downloaded_app_update,
            updates::schedule_app_update_on_exit,
            updates::check_file_exists_local,
            updates::reveal_downloaded_update,
            updates::open_external_url
        ])
        .build(tauri::generate_context!())
        .expect("error while building SpeedReplace");

    app.run(|app_handle, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            updates::run_pending_update_on_exit_sync(app_handle);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use speedreplace_core::FilterSpec;

    #[test]
    fn job_guard_removes_entry_on_drop() {
        let controls = OperationControls::default();
        {
            let (_guard, flag) = JobGuard::register(&controls.0, "job-1".into()).unwrap();
            assert!(!flag.load(Ordering::Relaxed));
            assert!(JobGuard::register(&controls.0, "job-1".into()).is_err());
        }
        assert!(controls.0.lock().unwrap().is_empty());
    }

    #[test]
    fn mutation_guard_blocks_concurrent_mutations_and_recovery() {
        let sync = OperationSync::default();
        let active = MutationGuard::try_acquire(&sync).unwrap();
        assert!(MutationGuard::try_acquire(&sync).is_err());
        assert!(sync.lock_when_idle().is_err());
        drop(active);
        assert!(sync.lock_when_idle().is_ok());
    }

    #[test]
    fn target_scope_rejects_unselected_paths() {
        let allowed = AllowedTargets::default();
        let folder = PathBuf::from("allowed_folder");
        authorize_paths(&allowed, std::slice::from_ref(&folder)).unwrap();

        let valid_request = ScanRequest {
            targets: vec![folder.to_string_lossy().into_owned()],
            filters: FilterSpec::default(),
            rules: vec![],
            encoding_overrides: [(
                folder.join("sub.txt").to_string_lossy().into_owned(),
                "UTF-8".into(),
            )]
            .into_iter()
            .collect(),
            default_encoding_override: None,
        };
        assert!(ensure_request_authorized(&allowed, &valid_request).is_ok());

        let invalid_request = ScanRequest {
            targets: vec!["other_folder".into()],
            filters: FilterSpec::default(),
            rules: vec![],
            encoding_overrides: Default::default(),
            default_encoding_override: None,
        };
        assert!(ensure_request_authorized(&allowed, &invalid_request).is_err());
    }
}
