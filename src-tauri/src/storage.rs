//! Windows File Vault discovery and the first, metadata-only catalog.
//! User files remain in place; the index lives under the registered volume's
//! private `.filemind` directory.

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Manager};

const FORMAT_VERSION: u32 = 2;
const INDEX_BATCH_SIZE: usize = 500;
const CR_REMOVE_VETOED_CODE: u32 = 23;
const MAX_EJECT_REQUESTS_PER_CONFIRMATION: u8 = 2;
const EJECT_RETRY_DELAY: Duration = Duration::from_millis(500);
const EJECT_OPERATION_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeCandidate {
    pub volume_id: String,
    pub serial: u32,
    pub device_serial: Option<String>,
    pub label: String,
    pub mount_path: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VaultSnapshot {
    pub registered: bool,
    pub connected: bool,
    pub status: String,
    pub label: Option<String>,
    pub mount_path: Option<String>,
    pub indexed_files: u64,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub error: Option<String>,
    pub candidates: Vec<VolumeCandidate>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Registration {
    volume_id: String,
    serial: u32,
    #[serde(default)]
    device_serial: Option<String>,
    label: String,
}

#[derive(Clone, Debug)]
struct EjectTargetIdentity {
    volume_guid: String,
    mount_path: String,
    physical_disk_number: u32,
    target_device_instance_id: String,
}

impl EjectTargetIdentity {
    fn matches(&self, other: &Self) -> bool {
        volume_id_matches(&self.volume_guid, &other.volume_guid)
            && self.mount_path.eq_ignore_ascii_case(&other.mount_path)
            && self.physical_disk_number == other.physical_disk_number
            && self
                .target_device_instance_id
                .eq_ignore_ascii_case(&other.target_device_instance_id)
    }
}

enum EjectAttemptError {
    Failed(String),
    Windows {
        config_manager_result: u32,
        veto_type: i32,
        veto_detail: String,
        veto_reason: String,
    },
}

impl EjectAttemptError {
    fn is_remove_vetoed(&self) -> bool {
        matches!(
            self,
            Self::Windows {
                config_manager_result: CR_REMOVE_VETOED_CODE,
                ..
            }
        )
    }

    fn message(&self) -> String {
        match self {
            Self::Failed(message) => message.clone(),
            Self::Windows {
                config_manager_result,
                veto_type,
                veto_detail,
                veto_reason,
                ..
            } => {
                let veto_detail = if veto_detail.is_empty() {
                    String::new()
                } else {
                    format!("; veto detail: {veto_detail}")
                };
                format!(
                    "Windows denied the safe-eject request (Configuration Manager error {config_manager_result}; veto type {veto_type}: {veto_reason}){veto_detail}. File Vault remains connected."
                )
            }
        }
    }
}

#[derive(Clone)]
struct PreparedEject {
    registration: Registration,
    volume: VolumeCandidate,
    target: EjectTargetIdentity,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum EjectPhase {
    #[default]
    Idle,
    Preparing,
    Prepared,
    Ejecting,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EjectWorkflowSnapshot {
    phase: EjectPhase,
    request_id: Option<String>,
    progress: Option<String>,
    error: Option<String>,
    attempt_number: u8,
}

#[derive(Clone, Default)]
pub struct VaultService {
    operations: Arc<OperationGate>,
    scan_active: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    scan_progress: Arc<Mutex<Option<ScanProgress>>>,
}

#[derive(Default)]
struct OperationGate {
    state: Mutex<OperationState>,
    changed: Condvar,
}

#[derive(Default)]
struct OperationState {
    busy: bool,
    active_snapshots: usize,
    eject_phase: EjectPhase,
    eject_request_id: Option<String>,
    eject_progress: Option<String>,
    eject_error: Option<String>,
    eject_attempt_number: u8,
    prepared_eject: Option<PreparedEject>,
    last_indexed_files: u64,
    last_snapshot: Option<VaultSnapshot>,
}

impl VaultService {
    fn begin_operation(&self) -> Result<OperationGuard, String> {
        self.begin_operation_with_scan(false)
    }

    fn begin_scan(&self) -> Result<OperationGuard, String> {
        self.begin_operation_with_scan(true)
    }

    fn snapshot_access(&self) -> Result<SnapshotAccess, String> {
        let mut state = self
            .operations
            .state
            .lock()
            .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
        match state.eject_phase {
            EjectPhase::Idle => {
                state.active_snapshots += 1;
                drop(state);
                Ok(SnapshotAccess::Catalog(SnapshotGuard(
                    self.operations.clone(),
                )))
            }
            EjectPhase::Preparing => Ok(SnapshotAccess::Cached(
                state.last_snapshot.clone().unwrap_or_default(),
            )),
            EjectPhase::Prepared => {
                state.active_snapshots += 1;
                let indexed_files = state.last_indexed_files;
                drop(state);
                Ok(SnapshotAccess::PhysicalOnly(
                    indexed_files,
                    SnapshotGuard(self.operations.clone()),
                ))
            }
            EjectPhase::Ejecting => Ok(SnapshotAccess::Cached(
                state.last_snapshot.clone().unwrap_or_default(),
            )),
        }
    }

    fn begin_operation_with_scan(&self, scan: bool) -> Result<OperationGuard, String> {
        let mut state = self
            .operations
            .state
            .lock()
            .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
        if state.eject_phase != EjectPhase::Idle {
            return Err("File Vault is reserved for safe ejection.".into());
        }
        if state.busy {
            return Err("A File Vault operation is already running.".into());
        }
        state.busy = true;
        if scan {
            self.cancel_requested.store(false, Ordering::Release);
            self.scan_active.store(true, Ordering::Release);
        }
        drop(state);
        Ok(OperationGuard(self.operations.clone()))
    }

    fn begin_preparation(
        &self,
        request_id: &str,
        publish_wait_progress: impl FnOnce() -> Result<(), String>,
    ) -> Result<EjectPreparationGuard, String> {
        let mut state = self
            .operations
            .state
            .lock()
            .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
        let scan_active = self.scan_active.load(Ordering::Acquire);
        eject_diagnostic(
            request_id,
            "preparation_started",
            serde_json::json!({
                "busy": state.busy,
                "activeSnapshots": state.active_snapshots,
                "ejectPhase": state.eject_phase,
                "indexingActive": scan_active
            }),
        );
        if state.eject_phase != EjectPhase::Idle {
            eject_diagnostic(
                request_id,
                "preparation_failed",
                serde_json::json!({"reason": "eject_workflow_already_active"}),
            );
            return Err("A File Vault eject workflow is already active.".into());
        }
        state.eject_phase = EjectPhase::Preparing;
        state.eject_request_id = Some(request_id.to_string());
        state.eject_progress = Some("Stopping active operations…".into());
        state.eject_error = None;
        state.eject_attempt_number = 0;
        state.prepared_eject = None;
        if scan_active {
            self.cancel_requested.store(true, Ordering::Release);
            eject_diagnostic(
                request_id,
                "active_operation_cancellation_requested",
                serde_json::json!({"indexingWasActive": true}),
            );
        } else {
            eject_diagnostic(
                request_id,
                "active_operation_cancellation_not_needed",
                serde_json::json!({"indexingWasActive": false}),
            );
        }
        drop(state);

        let guard = EjectPreparationGuard {
            operations: self.operations.clone(),
            request_id: request_id.to_string(),
            committed: false,
        };
        publish_wait_progress()?;
        let mut state = self
            .operations
            .state
            .lock()
            .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
        let wait_started = Instant::now();
        if state.busy || state.active_snapshots > 0 {
            eject_diagnostic(
                request_id,
                "active_operation_wait_started",
                serde_json::json!({
                    "busy": state.busy,
                    "activeSnapshots": state.active_snapshots
                }),
            );
        }
        while state.busy || state.active_snapshots > 0 {
            let remaining = EJECT_OPERATION_WAIT_TIMEOUT.saturating_sub(wait_started.elapsed());
            if remaining.is_zero() {
                eject_diagnostic(
                    request_id,
                    "preparation_wait_timed_out",
                    serde_json::json!({
                        "busy": state.busy,
                        "activeSnapshots": state.active_snapshots,
                        "waitedMs": wait_started.elapsed().as_millis()
                    }),
                );
                return Err("File Vault operations did not stop within 30 seconds; the vault remains connected.".into());
            }
            let (next_state, timeout) = self
                .operations
                .changed
                .wait_timeout(state, remaining)
                .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
            state = next_state;
            if timeout.timed_out() && (state.busy || state.active_snapshots > 0) {
                eject_diagnostic(
                    request_id,
                    "preparation_wait_timed_out",
                    serde_json::json!({
                        "busy": state.busy,
                        "activeSnapshots": state.active_snapshots,
                        "waitedMs": wait_started.elapsed().as_millis()
                    }),
                );
                return Err("File Vault operations did not stop within 30 seconds; the vault remains connected.".into());
            }
        }
        let indexing_active = self.scan_active.load(Ordering::Acquire);
        if scan_active {
            eject_diagnostic(
                request_id,
                "active_operation_cancellation_completed",
                serde_json::json!({
                    "indexingActive": indexing_active,
                    "waitedMs": wait_started.elapsed().as_millis()
                }),
            );
        }
        eject_diagnostic(
            request_id,
            "active_operations_released",
            serde_json::json!({
                "busy": state.busy,
                "activeSnapshots": state.active_snapshots,
                "indexingActive": indexing_active,
                "waitedMs": wait_started.elapsed().as_millis()
            }),
        );
        drop(state);
        if indexing_active {
            return Err(
                "File Vault indexing did not finish cleanly; the vault remains connected.".into(),
            );
        }
        eject_diagnostic(
            request_id,
            "active_operation_wait_completed",
            serde_json::json!({"waitedMs": wait_started.elapsed().as_millis()}),
        );
        Ok(guard)
    }

    fn publish_eject_progress(
        &self,
        app: &AppHandle,
        request_id: &str,
        event: &str,
        progress: &str,
    ) -> Result<(), String> {
        let snapshot = {
            let mut state = self
                .operations
                .state
                .lock()
                .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
            if state.eject_request_id.as_deref() != Some(request_id)
                || !matches!(
                    state.eject_phase,
                    EjectPhase::Preparing | EjectPhase::Ejecting
                )
            {
                return Err("The File Vault eject workflow changed unexpectedly.".into());
            }
            state.eject_progress = Some(progress.to_string());
            workflow_snapshot(&state)
        };
        eject_diagnostic(
            request_id,
            event,
            serde_json::json!({"phase": snapshot.phase, "progress": progress}),
        );
        if let Err(error) = app.emit("file-vault-eject-progress", snapshot) {
            eject_diagnostic(
                request_id,
                "progress_event_delivery_failed",
                serde_json::json!({"error": error.to_string(), "progress": progress}),
            );
        }
        Ok(())
    }

    fn workflow_snapshot(&self) -> Result<EjectWorkflowSnapshot, String> {
        self.operations
            .state
            .lock()
            .map(|state| workflow_snapshot(&state))
            .map_err(|_| "File Vault operation state is unavailable.".into())
    }

    fn record_snapshot(&self, snapshot: &VaultSnapshot) {
        if let Ok(mut state) = self.operations.state.lock() {
            state.last_indexed_files = snapshot.indexed_files;
            state.last_snapshot = Some(snapshot.clone());
        }
    }

    fn begin_confirmation(&self, request_id: &str) -> Result<EjectConfirmationGuard, String> {
        let mut state = self
            .operations
            .state
            .lock()
            .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
        if state.eject_phase != EjectPhase::Prepared
            || state.eject_request_id.as_deref() != Some(request_id)
        {
            return Err("File Vault is not prepared for this eject confirmation.".into());
        }
        if state.active_snapshots > 0 {
            return Err("File Vault status is still being checked; try confirming again.".into());
        }
        let prepared = state
            .prepared_eject
            .clone()
            .ok_or("Prepared File Vault identity is unavailable.")?;
        state.eject_phase = EjectPhase::Ejecting;
        state.eject_progress = Some("Revalidating File Vault identity…".into());
        state.eject_error = None;
        state.eject_attempt_number = state.eject_attempt_number.saturating_add(1);
        let attempt_number = state.eject_attempt_number;
        drop(state);
        eject_diagnostic(
            request_id,
            "confirmation_accepted",
            serde_json::json!({"attemptNumber": attempt_number}),
        );
        Ok(EjectConfirmationGuard {
            operations: self.operations.clone(),
            request_id: request_id.to_string(),
            prepared,
            attempt_number,
            completed: false,
        })
    }

    fn cancel_prepared(&self, request_id: &str) -> Result<(), String> {
        let mut state = self
            .operations
            .state
            .lock()
            .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
        if state.eject_phase != EjectPhase::Prepared
            || state.eject_request_id.as_deref() != Some(request_id)
        {
            return Err("File Vault is not waiting for confirmation.".into());
        }
        state.eject_phase = EjectPhase::Idle;
        state.eject_request_id = None;
        state.eject_progress = None;
        state.eject_error = None;
        state.eject_attempt_number = 0;
        state.prepared_eject = None;
        self.operations.changed.notify_all();
        drop(state);
        eject_diagnostic(
            request_id,
            "confirmation_cancelled",
            serde_json::json!({"stateRestored": true}),
        );
        eject_diagnostic(
            request_id,
            "eject_lock_released",
            serde_json::json!({"phase": "idle", "reason": "user_cancelled"}),
        );
        Ok(())
    }
}

fn workflow_snapshot(state: &OperationState) -> EjectWorkflowSnapshot {
    EjectWorkflowSnapshot {
        phase: state.eject_phase,
        request_id: state.eject_request_id.clone(),
        progress: state.eject_progress.clone(),
        error: state.eject_error.clone(),
        attempt_number: state.eject_attempt_number,
    }
}

struct SnapshotGuard(Arc<OperationGate>);

enum SnapshotAccess {
    Catalog(SnapshotGuard),
    PhysicalOnly(u64, SnapshotGuard),
    Cached(VaultSnapshot),
}

impl Drop for SnapshotGuard {
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.active_snapshots -= 1;
        self.0.changed.notify_all();
    }
}

struct OperationGuard(Arc<OperationGate>);

impl Drop for OperationGuard {
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.busy = false;
        self.0.changed.notify_all();
    }
}

struct EjectPreparationGuard {
    operations: Arc<OperationGate>,
    request_id: String,
    committed: bool,
}

impl EjectPreparationGuard {
    fn commit(mut self, prepared: PreparedEject) -> Result<EjectWorkflowSnapshot, String> {
        let mut state = self
            .operations
            .state
            .lock()
            .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
        if state.eject_phase != EjectPhase::Preparing
            || state.eject_request_id.as_deref() != Some(&self.request_id)
        {
            return Err("File Vault preparation state changed before it completed.".into());
        }
        state.eject_phase = EjectPhase::Prepared;
        state.eject_progress = None;
        state.prepared_eject = Some(prepared);
        let snapshot = workflow_snapshot(&state);
        self.committed = true;
        self.operations.changed.notify_all();
        drop(state);
        eject_diagnostic(
            &self.request_id,
            "preparation_completed",
            serde_json::json!({"phase": "prepared"}),
        );
        eject_diagnostic(
            &self.request_id,
            "eject_lock_retained",
            serde_json::json!({"phase": "prepared"}),
        );
        Ok(snapshot)
    }
}

impl Drop for EjectPreparationGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut state = self
            .operations
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.eject_phase == EjectPhase::Preparing
            && state.eject_request_id.as_deref() == Some(&self.request_id)
        {
            state.eject_phase = EjectPhase::Idle;
            state.eject_request_id = None;
            state.eject_progress = None;
            state.eject_error = None;
            state.eject_attempt_number = 0;
            state.prepared_eject = None;
            self.operations.changed.notify_all();
            eject_diagnostic(
                &self.request_id,
                "preparation_lock_released",
                serde_json::json!({"phase": "idle"}),
            );
            eject_diagnostic(
                &self.request_id,
                "eject_state_restored",
                serde_json::json!({"phase": "idle"}),
            );
        }
    }
}

struct EjectConfirmationGuard {
    operations: Arc<OperationGate>,
    request_id: String,
    prepared: PreparedEject,
    attempt_number: u8,
    completed: bool,
}

impl EjectConfirmationGuard {
    fn finish(mut self, result: Result<(), String>) -> Result<(), String> {
        let mut state = self
            .operations
            .state
            .lock()
            .map_err(|_| "File Vault operation state is unavailable.".to_string())?;
        if state.eject_phase != EjectPhase::Ejecting
            || state.eject_request_id.as_deref() != Some(&self.request_id)
        {
            return Err("File Vault eject confirmation state changed unexpectedly.".into());
        }
        match &result {
            Ok(()) => {
                state.eject_phase = EjectPhase::Idle;
                state.eject_request_id = None;
                state.eject_progress = None;
                state.eject_error = None;
                state.eject_attempt_number = 0;
                state.prepared_eject = None;
            }
            Err(error) => {
                state.eject_phase = EjectPhase::Prepared;
                state.eject_progress = None;
                state.eject_error = Some(error.clone());
                state.prepared_eject = Some(self.prepared.clone());
            }
        }
        self.completed = true;
        self.operations.changed.notify_all();
        drop(state);
        match &result {
            Ok(()) => {
                eject_diagnostic(
                    &self.request_id,
                    "eject_state_disconnected_verified",
                    serde_json::json!({"attemptNumber": self.attempt_number}),
                );
                eject_diagnostic(
                    &self.request_id,
                    "eject_lock_released",
                    serde_json::json!({"phase": "idle", "reason": "removal_verified"}),
                );
            }
            Err(error) => {
                eject_diagnostic(
                    &self.request_id,
                    "eject_state_returned_prepared",
                    serde_json::json!({
                        "attemptNumber": self.attempt_number,
                        "error": error
                    }),
                );
                eject_diagnostic(
                    &self.request_id,
                    "eject_lock_retained",
                    serde_json::json!({"phase": "prepared"}),
                );
            }
        }
        result
    }
}

impl Drop for EjectConfirmationGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let mut state = self
            .operations
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.eject_phase == EjectPhase::Ejecting
            && state.eject_request_id.as_deref() == Some(&self.request_id)
        {
            state.eject_phase = EjectPhase::Prepared;
            state.eject_progress = None;
            state.eject_error =
                Some("The eject operation ended unexpectedly; File Vault remains prepared.".into());
            state.prepared_eject = Some(self.prepared.clone());
            self.operations.changed.notify_all();
            eject_diagnostic(
                &self.request_id,
                "eject_unexpectedly_interrupted",
                serde_json::json!({
                    "attemptNumber": self.attempt_number,
                    "phase": "prepared"
                }),
            );
        }
    }
}

struct ScanActiveGuard(Arc<AtomicBool>);

impl Drop for ScanActiveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn app_data(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_local_data_dir()
        .map(|p| p.join("storage"))
        .map_err(|e| e.to_string())
}

fn read_registration(app: &AppHandle) -> Result<Option<Registration>, String> {
    let path = app_data(app)?.join("vault-registration.json");
    if !path.exists() {
        return Ok(None);
    }
    let bytes =
        fs::read(path).map_err(|e| format!("Could not read File Vault registration: {e}"))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| format!("File Vault registration is invalid: {e}"))
}

fn write_registration(app: &AppHandle, registration: &Registration) -> Result<(), String> {
    let dir = app_data(app)?;
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create local app data folder: {e}"))?;
    let temp = dir.join("vault-registration.json.tmp");
    let target = dir.join("vault-registration.json");
    let bytes = serde_json::to_vec_pretty(registration).map_err(|e| e.to_string())?;
    fs::write(&temp, bytes).map_err(|e| format!("Could not save registration: {e}"))?;
    fs::rename(temp, target).map_err(|e| format!("Could not finalize registration: {e}"))
}

fn initialize_private_store(root: &Path, registration: &Registration) -> Result<(), String> {
    validate_volume_mount(root)?;
    let private = root.join(".filemind");
    let marker = private.join("manifest.json");
    let private_existed = match fs::symlink_metadata(&private) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(format!(
                "Could not inspect private Filemind directory {}: {error}",
                private.display()
            ));
        }
    };
    ensure_directory(&private)?;
    if private_existed {
        match fs::symlink_metadata(&marker) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "Existing Filemind directory {} has no identity marker; it was left untouched.",
                    private.display()
                ));
            }
            Err(error) => {
                return Err(format!(
                    "Could not inspect Filemind identity marker {}: {error}",
                    marker.display()
                ));
            }
        }
        ensure_regular_file(&marker)?;
        let existing_bytes = fs::read(&marker).map_err(|e| {
            format!(
                "Could not read Filemind identity marker {}: {e}",
                marker.display()
            )
        })?;
        let existing: Registration = serde_json::from_slice(&existing_bytes).map_err(|e| {
            format!(
                "Could not parse Filemind identity marker {}; it was left untouched: {e}",
                marker.display()
            )
        })?;
        if existing.volume_id != registration.volume_id
            || existing.serial != registration.serial
            || existing.device_serial != registration.device_serial
        {
            return Err(format!(
                "Filemind identity at {} does not match the selected volume; it was left untouched.",
                marker.display()
            ));
        }
    } else {
        let marker_bytes = serde_json::to_vec_pretty(registration).map_err(|e| {
            format!(
                "Could not encode Filemind identity for {}: {e}",
                marker.display()
            )
        })?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
            .map_err(|e| {
                format!(
                    "Could not create Filemind identity marker {}: {e}",
                    marker.display()
                )
            })?;
        file.write_all(&marker_bytes).map_err(|e| {
            format!(
                "Could not write Filemind identity marker {}: {e}",
                marker.display()
            )
        })?;
    }
    const PRIVATE_DIRECTORIES: &[&[&str]] = &[
        &["config"],
        &["index"],
        &["index", "extracted-text"],
        &["index", "ocr"],
        &["cache"],
        &["cache", "thumbnails"],
        &["cache", "previews"],
        &["cache", "temp"],
        &["history"],
        &["recovery"],
    ];
    for components in PRIVATE_DIRECTORIES {
        let mut directory = private.clone();
        for component in *components {
            directory.push(component);
            ensure_directory(&directory)?;
        }
    }
    let db = private.join("index").join("catalog.sqlite3");
    if fs::symlink_metadata(&db).is_ok() {
        ensure_regular_file(&db)?;
    }
    let conn = Connection::open(&db)
        .map_err(|e| format!("Could not open Filemind catalog {}: {e}", db.display()))?;
    conn.execute_batch("PRAGMA journal_mode=WAL;
      PRAGMA foreign_keys=ON;
      CREATE TABLE IF NOT EXISTS vault_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS files(file_id INTEGER PRIMARY KEY, relative_path TEXT NOT NULL UNIQUE, name TEXT NOT NULL, extension TEXT NOT NULL, size INTEGER NOT NULL, modified_unix INTEGER, indexed_at INTEGER NOT NULL, present INTEGER NOT NULL DEFAULT 1, last_seen_run INTEGER);
      CREATE INDEX IF NOT EXISTS files_name_idx ON files(name COLLATE NOCASE);
      CREATE INDEX IF NOT EXISTS files_path_idx ON files(relative_path COLLATE NOCASE);
      CREATE TABLE IF NOT EXISTS extracted_text(file_id INTEGER PRIMARY KEY REFERENCES files(file_id) ON DELETE CASCADE, text TEXT NOT NULL, content_hash TEXT, source TEXT NOT NULL, extracted_at INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS index_runs(run_id INTEGER PRIMARY KEY, started_at INTEGER NOT NULL, completed_at INTEGER, status TEXT NOT NULL, files_seen INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE IF NOT EXISTS scan_issues(issue_id INTEGER PRIMARY KEY, run_id INTEGER NOT NULL, relative_path TEXT NOT NULL, kind TEXT NOT NULL, reason TEXT NOT NULL, recorded_at INTEGER NOT NULL);
      CREATE INDEX IF NOT EXISTS scan_issues_run_idx ON scan_issues(run_id,kind,relative_path);
      CREATE TABLE IF NOT EXISTS operation_history(operation_id INTEGER PRIMARY KEY, kind TEXT NOT NULL, details TEXT NOT NULL, created_at INTEGER NOT NULL);
      INSERT INTO vault_meta(key,value) VALUES('format_version','1') ON CONFLICT(key) DO NOTHING;")
        .map_err(|e| format!("Could not initialize Filemind catalog schema at {}: {e}", db.display()))?;
    let version: String = conn
        .query_row(
            "SELECT value FROM vault_meta WHERE key='format_version'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("Could not read catalog version from {}: {e}", db.display()))?;
    let old_version = version.parse::<u32>().unwrap_or(0);
    if old_version == 1 {
        let has_last_seen_run = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(files)")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
                .iter()
                .any(|name| name == "last_seen_run")
        };
        if !has_last_seen_run {
            conn.execute("ALTER TABLE files ADD COLUMN last_seen_run INTEGER", [])
                .map_err(|e| format!("Could not migrate Filemind catalog {}: {e}", db.display()))?;
        }
        conn.execute(
            "UPDATE vault_meta SET value=?1 WHERE key='format_version'",
            [FORMAT_VERSION.to_string()],
        )
        .map_err(|e| {
            format!(
                "Could not record migrated catalog version at {}: {e}",
                db.display()
            )
        })?;
    } else if old_version != FORMAT_VERSION {
        return Err(format!(
            "Unsupported Filemind catalog version {version} at {}.",
            db.display()
        ));
    }
    Ok(())
}

fn ensure_directory(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => Err(format!(
            "{} must be a normal directory; the path was left untouched.",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path)
                .map_err(|e| format!("Could not create directory path {}: {e}", path.display()))?;
            match fs::symlink_metadata(path) {
                Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Ok(()),
                Ok(_) => Err(format!(
                    "{} is not a normal directory; the path was left untouched.",
                    path.display()
                )),
                Err(error) => Err(format!(
                    "Could not verify created directory {}: {error}",
                    path.display()
                )),
            }
        }
        Err(error) => Err(format!("Could not inspect {}: {error}", path.display())),
    }
}

fn validate_volume_mount(root: &Path) -> Result<(), String> {
    if !root.is_absolute() {
        return Err(format!(
            "Selected volume mount path {} is not absolute.",
            root.display()
        ));
    }
    let metadata = fs::symlink_metadata(root).map_err(|e| {
        format!(
            "Could not inspect selected volume mount path {}: {e}",
            root.display()
        )
    })?;
    if is_link_or_reparse_point(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "Selected volume mount path {} is not an accessible directory.",
            root.display()
        ));
    }
    fs::read_dir(root).map_err(|e| {
        format!(
            "Could not access selected volume mount path {}: {e}",
            root.display()
        )
    })?;
    Ok(())
}

fn ensure_regular_file(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|e| format!("Could not inspect {}: {e}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!(
            "{} must be a regular file; the path was left untouched.",
            path.display()
        ));
    }
    Ok(())
}

fn db_for(root: &Path) -> Result<Connection, String> {
    let private = root.join(".filemind");
    let index = private.join("index");
    let manifest = private.join("manifest.json");
    let catalog = index.join("catalog.sqlite3");
    ensure_directory(&private)?;
    ensure_directory(&index)?;
    ensure_regular_file(&manifest)?;
    ensure_regular_file(&catalog)?;
    Connection::open_with_flags(catalog, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| format!("Could not open the catalog: {e}"))
}

fn epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn eject_diagnostic(request_id: &str, event: &str, mut details: serde_json::Value) {
    if let Some(fields) = details.as_object_mut() {
        fields.insert(
            "timestampUnixMs".into(),
            serde_json::json!(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            ),
        );
        fields.insert("requestId".into(), serde_json::json!(request_id));
        fields.insert("event".into(), serde_json::json!(event));
    }
    eprintln!("FILEMIND_EJECT_DIAGNOSTIC {details}");
}

fn device_identity_matches(registered: Option<&str>, detected: Option<&str>) -> bool {
    match (registered, detected) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, _) => true,
        _ => false,
    }
}

fn volume_id_matches(left: &str, right: &str) -> bool {
    left.trim_end_matches('\\')
        .eq_ignore_ascii_case(right.trim_end_matches('\\'))
}

fn optional_identity_matches(first: Option<&str>, current: Option<&str>) -> bool {
    match (first, current) {
        (Some(first), Some(current)) => first.eq_ignore_ascii_case(current),
        (None, None) => true,
        _ => false,
    }
}

fn same_mounted_volume_identity(first: &VolumeCandidate, current: &VolumeCandidate) -> bool {
    volume_id_matches(&first.volume_id, &current.volume_id)
        && first.serial == current.serial
        && optional_identity_matches(
            first.device_serial.as_deref(),
            current.device_serial.as_deref(),
        )
        && first.mount_path.eq_ignore_ascii_case(&current.mount_path)
}

#[tauri::command]
pub fn get_vault_snapshot(
    app: AppHandle,
    state: tauri::State<'_, VaultService>,
) -> Result<VaultSnapshot, String> {
    match state.snapshot_access()? {
        SnapshotAccess::Catalog(_snapshot) => {
            let snapshot = read_vault_snapshot(&app)?;
            state.record_snapshot(&snapshot);
            Ok(snapshot)
        }
        SnapshotAccess::PhysicalOnly(indexed_files, _snapshot) => {
            let snapshot = read_vault_presence_snapshot(&app, indexed_files)?;
            state.record_snapshot(&snapshot);
            Ok(snapshot)
        }
        SnapshotAccess::Cached(snapshot) => Ok(snapshot),
    }
}

fn read_vault_presence_snapshot(
    app: &AppHandle,
    indexed_files: u64,
) -> Result<VaultSnapshot, String> {
    let registration = read_registration(app)?;
    let candidates = discover_volumes()?;
    let Some(registration) = registration else {
        return Ok(VaultSnapshot {
            status: "unregistered".into(),
            candidates,
            ..Default::default()
        });
    };
    let signature_match = candidates
        .iter()
        .find(|candidate| {
            volume_id_matches(&candidate.volume_id, &registration.volume_id)
                && candidate.serial == registration.serial
        })
        .cloned();
    let connected = candidates
        .iter()
        .find(|candidate| {
            volume_id_matches(&candidate.volume_id, &registration.volume_id)
                && candidate.serial == registration.serial
                && device_identity_matches(
                    registration.device_serial.as_deref(),
                    candidate.device_serial.as_deref(),
                )
        })
        .cloned();
    let Some(volume) = connected else {
        if let Some(candidate) = signature_match {
            return Ok(VaultSnapshot {
                registered: true,
                status: "identity-mismatch".into(),
                label: Some(candidate.label),
                mount_path: Some(candidate.mount_path),
                candidates,
                error: Some(
                    "A volume with the registered volume signature is mounted, but its physical device identity differs. Storage actions are blocked.".into(),
                ),
                ..Default::default()
            });
        }
        return Ok(VaultSnapshot {
            registered: true,
            status: "disconnected".into(),
            label: Some(registration.label),
            candidates,
            ..Default::default()
        });
    };
    Ok(VaultSnapshot {
        registered: true,
        connected: true,
        status: "connected".into(),
        label: Some(volume.label),
        mount_path: Some(volume.mount_path),
        indexed_files,
        total_bytes: volume.total_bytes,
        free_bytes: volume.free_bytes,
        candidates,
        ..Default::default()
    })
}

fn read_vault_snapshot(app: &AppHandle) -> Result<VaultSnapshot, String> {
    let registration = read_registration(app)?;
    let candidates = discover_volumes()?;
    let Some(reg) = registration else {
        return Ok(VaultSnapshot {
            status: "unregistered".into(),
            candidates,
            ..Default::default()
        });
    };
    let volume_signature_match = candidates
        .iter()
        .find(|c| c.volume_id.eq_ignore_ascii_case(&reg.volume_id) && c.serial == reg.serial)
        .cloned();
    let found = candidates
        .iter()
        .find(|c| {
            c.volume_id.eq_ignore_ascii_case(&reg.volume_id)
                && c.serial == reg.serial
                && device_identity_matches(reg.device_serial.as_deref(), c.device_serial.as_deref())
        })
        .cloned();
    let Some(volume) = found else {
        if let Some(candidate) = volume_signature_match {
            return Ok(VaultSnapshot { registered: true, status: "identity-mismatch".into(), label: Some(candidate.label), mount_path: Some(candidate.mount_path), candidates, error: Some("A volume with the registered volume signature is mounted, but its physical device identity differs. Storage actions are blocked.".into()), ..Default::default() });
        }
        return Ok(VaultSnapshot {
            registered: true,
            status: "disconnected".into(),
            label: Some(reg.label),
            candidates,
            ..Default::default()
        });
    };
    let private = Path::new(&volume.mount_path).join(".filemind");
    let marker_path = private.join("manifest.json");
    let marker: Result<Registration, _> = ensure_directory(&private)
        .and_then(|_| ensure_regular_file(&marker_path))
        .and_then(|_| fs::read(&marker_path).map_err(|e| e.to_string()))
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()));
    if marker
        .as_ref()
        .map(|m| {
            m.volume_id != reg.volume_id
                || m.serial != reg.serial
                || m.device_serial != reg.device_serial
        })
        .unwrap_or(true)
    {
        return Ok(VaultSnapshot { registered: true, status: "identity-mismatch".into(), label: Some(reg.label), mount_path: Some(volume.mount_path), candidates, error: Some("The mounted volume's Filemind identity marker does not match the saved registration.".into()), ..Default::default() });
    }
    let db = db_for(Path::new(&volume.mount_path))
        .map_err(|e| format!("Could not open the File Vault catalog: {e}"))?;
    let indexed_files = db
        .query_row("SELECT count(*) FROM files WHERE present=1", [], |r| {
            r.get::<_, i64>(0)
        })
        .map_err(|e| format!("Could not read the File Vault catalog: {e}"))?
        .max(0) as u64;
    Ok(VaultSnapshot {
        registered: true,
        connected: true,
        status: "connected".into(),
        label: Some(volume.label),
        mount_path: Some(volume.mount_path),
        indexed_files,
        total_bytes: volume.total_bytes,
        free_bytes: volume.free_bytes,
        candidates,
        ..Default::default()
    })
}

#[tauri::command]
pub fn register_file_vault(
    app: AppHandle,
    state: tauri::State<'_, VaultService>,
    volume_id: String,
    serial: u32,
    device_serial: Option<String>,
) -> Result<VaultSnapshot, String> {
    let _operation = state.begin_operation()?;
    let volume = discover_volumes()?
        .into_iter()
        .find(|v| {
            v.volume_id.eq_ignore_ascii_case(&volume_id)
                && v.serial == serial
                && v.device_serial == device_serial
        })
        .ok_or("The selected external volume identity is no longer available.")?;
    let registration = Registration {
        volume_id: volume.volume_id.clone(),
        serial: volume.serial,
        device_serial: volume.device_serial.clone(),
        label: volume.label.clone(),
    };
    initialize_private_store(Path::new(&volume.mount_path), &registration)?;
    write_registration(&app, &registration)?;
    read_vault_snapshot(&app)
}

#[tauri::command]
pub async fn scan_file_vault(
    app: AppHandle,
    state: tauri::State<'_, VaultService>,
) -> Result<ScanSummary, String> {
    {
        let mut progress = state
            .scan_progress
            .lock()
            .map_err(|_| "File Vault progress state is unavailable.".to_string())?;
        *progress = None;
    }
    let operation = state.begin_scan()?;
    let app = app.clone();
    let cancel_requested = state.cancel_requested.clone();
    let scan_progress = state.scan_progress.clone();
    let scan_active = state.scan_active.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        let _scan_active = ScanActiveGuard(scan_active);
        scan_registered_vault(&app, &cancel_requested, &scan_progress)
    })
    .await
    .map_err(|error| format!("File Vault indexing task failed: {error}"))?
}

#[tauri::command]
pub fn cancel_file_vault_scan(state: tauri::State<'_, VaultService>) -> Result<(), String> {
    if !state.scan_active.load(Ordering::Acquire) {
        return Err("No File Vault indexing run is active.".into());
    }
    state.cancel_requested.store(true, Ordering::Release);
    Ok(())
}

#[tauri::command]
pub fn get_file_vault_scan_progress(
    state: tauri::State<'_, VaultService>,
) -> Result<Option<ScanProgress>, String> {
    state
        .scan_progress
        .lock()
        .map(|progress| progress.clone())
        .map_err(|_| "File Vault progress state is unavailable.".into())
}

fn scan_registered_vault(
    app: &AppHandle,
    cancel_requested: &AtomicBool,
    scan_progress: &Mutex<Option<ScanProgress>>,
) -> Result<ScanSummary, String> {
    let reg = read_registration(app)?.ok_or("Register a File Vault before indexing.")?;
    let candidates = discover_volumes()?;
    let volume = candidates
        .iter()
        .find(|v| v.volume_id.eq_ignore_ascii_case(&reg.volume_id) && v.serial == reg.serial)
        .ok_or("File Vault is disconnected.")?;
    if !device_identity_matches(
        reg.device_serial.as_deref(),
        volume.device_serial.as_deref(),
    ) {
        return Err("File Vault identity mismatch. No indexing was started.".into());
    }
    let root = Path::new(&volume.mount_path);
    validate_marker(root, &reg)?;
    let mut db = db_for(root)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS scan_issues(issue_id INTEGER PRIMARY KEY, run_id INTEGER NOT NULL, relative_path TEXT NOT NULL, kind TEXT NOT NULL, reason TEXT NOT NULL, recorded_at INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS scan_issues_run_idx ON scan_issues(run_id,kind,relative_path);",
    )
    .map_err(|e| format!("Could not prepare the catalog for indexing: {e}"))?;
    db.execute(
        "INSERT INTO index_runs(started_at,status) VALUES(?1,'running')",
        [epoch()],
    )
    .map_err(|e| format!("Could not start the catalog indexing run: {e}"))?;
    let run_id = db.last_insert_rowid();
    let (scan_result, flush_result, mut summary) = {
        let mut scanner = IndexScanner::new(root, &reg, &mut db, run_id, cancel_requested)
            .with_progress(scan_progress);
        let scan_result = scanner.scan_directory(root);
        let flush_result = scanner.flush();
        let summary = scanner.summary();
        (scan_result, flush_result, summary)
    };
    if let Err(flush_error) = flush_result {
        let failure = match &scan_result {
            Err(scan_error) => format!("{scan_error}; additionally, {flush_error}"),
            Ok(()) => flush_error,
        };
        finish_failed_run(&db, run_id, summary.indexed_files, &failure)?;
        return Err(failure);
    }
    if let Err(error) = scan_result {
        finish_failed_run(&db, run_id, summary.indexed_files, &error)?;
        return Err(error);
    }
    if summary.status != "cancelled" {
        match mark_unseen_files(&mut db, run_id, cancel_requested) {
            Ok(true) => summary.status = "cancelled".into(),
            Ok(false) => {}
            Err(error) => {
                finish_failed_run(&db, run_id, summary.indexed_files, &error)?;
                return Err(error);
            }
        }
    }
    db.execute(
        "UPDATE index_runs SET completed_at=?1,status=?2,files_seen=?3 WHERE run_id=?4",
        params![
            epoch(),
            summary.status,
            summary.indexed_files as i64,
            run_id
        ],
    )
    .map_err(|e| format!("Could not finalize the catalog indexing run: {e}"))?;
    Ok(summary)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanIssue {
    relative_path: String,
    kind: String,
    reason: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanSummary {
    files_discovered: u64,
    indexed_files: u64,
    files_skipped: u64,
    skipped_directories: u64,
    failed_files: u64,
    failed_entries: u64,
    directories_visited: u64,
    status: String,
    issues: Vec<ScanIssue>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanProgress {
    files_discovered: u64,
    files_indexed: u64,
    directories_visited: u64,
    current_path: String,
}

struct FileRecord {
    relative_path: String,
    name: String,
    extension: String,
    size: i64,
    modified_unix: Option<i64>,
}

enum PendingIndexWrite {
    File(FileRecord),
    Issue(ScanIssue),
}

struct IndexScanner<'a> {
    root: &'a Path,
    registration: &'a Registration,
    db: &'a mut Connection,
    run_id: i64,
    cancel_requested: &'a AtomicBool,
    cancelled: bool,
    last_progress: Instant,
    scan_progress: Option<&'a Mutex<Option<ScanProgress>>>,
    pending: Vec<PendingIndexWrite>,
    summary: ScanSummary,
}

impl<'a> IndexScanner<'a> {
    fn new(
        root: &'a Path,
        registration: &'a Registration,
        db: &'a mut Connection,
        run_id: i64,
        cancel_requested: &'a AtomicBool,
    ) -> Self {
        Self {
            root,
            registration,
            db,
            run_id,
            cancel_requested,
            cancelled: false,
            last_progress: Instant::now(),
            scan_progress: None,
            pending: Vec::with_capacity(INDEX_BATCH_SIZE),
            summary: ScanSummary {
                files_discovered: 0,
                indexed_files: 0,
                files_skipped: 0,
                skipped_directories: 0,
                failed_files: 0,
                failed_entries: 0,
                directories_visited: 0,
                status: "complete".into(),
                issues: Vec::new(),
            },
        }
    }

    fn with_progress(mut self, scan_progress: &'a Mutex<Option<ScanProgress>>) -> Self {
        self.scan_progress = Some(scan_progress);
        self
    }

    fn summary(&self) -> ScanSummary {
        ScanSummary {
            files_discovered: self.summary.files_discovered,
            indexed_files: self.summary.indexed_files,
            files_skipped: self.summary.files_skipped,
            skipped_directories: self.summary.skipped_directories,
            failed_files: self.summary.failed_files,
            failed_entries: self.summary.failed_entries,
            directories_visited: self.summary.directories_visited,
            status: if self.cancelled {
                "cancelled".into()
            } else {
                scan_status(&self.summary)
            },
            issues: self.summary.issues.clone(),
        }
    }

    fn scan_directory(&mut self, directory: &Path) -> Result<(), String> {
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancelled = true;
            return Ok(());
        }
        self.summary.directories_visited += 1;
        self.emit_progress(directory)?;
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if directory == self.root => {
                return Err(format!(
                    "Could not read File Vault root {}: {error}",
                    directory.display()
                ));
            }
            Err(error) => {
                self.record_failure(directory, "directory", &error)?;
                return Ok(());
            }
        };
        for entry in entries {
            if self.cancel_requested.load(Ordering::Acquire) {
                self.cancelled = true;
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.record_failure(directory, "entry", &error)?;
                    continue;
                }
            };
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    self.record_failure(&path, "entry", &error)?;
                    continue;
                }
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                self.index_directory(&path)?;
            } else if file_type.is_file() {
                self.index_file(&path)?;
            }
        }
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancelled = true;
        }
        Ok(())
    }

    fn index_directory(&mut self, path: &Path) -> Result<(), String> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.record_failure(path, "directory", &error)?;
                return Ok(());
            }
        };
        if is_link_or_reparse_point(&metadata) || !metadata.is_dir() {
            return Ok(());
        }
        if path
            .file_name()
            .map(is_excluded_directory_name)
            .unwrap_or(false)
        {
            self.queue_issue(ScanIssue {
                relative_path: self.relative_path(path),
                kind: "excluded_directory".into(),
                reason: "Excluded from ordinary file indexing.".into(),
            })?;
            return Ok(());
        }
        self.scan_directory(path)
    }

    fn index_file(&mut self, path: &Path) -> Result<(), String> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.summary.files_discovered += 1;
                self.record_failure(path, "file", &error)?;
                return Ok(());
            }
        };
        if is_link_or_reparse_point(&metadata) {
            return Ok(());
        }
        if metadata.is_dir() {
            return self.index_directory(path);
        }
        if !metadata.is_file() {
            return Ok(());
        }
        self.summary.files_discovered += 1;
        let relative_path = self.relative_path(path);
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy())
            .unwrap_or_default();
        let extension = path
            .extension()
            .map(|value| value.to_string_lossy())
            .unwrap_or_default();
        let modified_unix = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs() as i64);
        self.pending.push(PendingIndexWrite::File(FileRecord {
            relative_path,
            name: name.into_owned(),
            extension: extension.into_owned(),
            size: metadata.len().min(i64::MAX as u64) as i64,
            modified_unix,
        }));
        self.flush_if_full()?;
        self.emit_progress(path)
    }

    fn emit_progress(&mut self, path: &Path) -> Result<(), String> {
        if self.last_progress.elapsed() < std::time::Duration::from_millis(500) {
            return Ok(());
        }
        let progress = ScanProgress {
            files_discovered: self.summary.files_discovered,
            files_indexed: self.summary.indexed_files,
            directories_visited: self.summary.directories_visited,
            current_path: self.relative_path(path),
        };
        if let Some(scan_progress) = self.scan_progress {
            *scan_progress
                .lock()
                .map_err(|_| "File Vault progress state is unavailable.".to_string())? =
                Some(progress);
        }
        self.last_progress = Instant::now();
        Ok(())
    }

    fn relative_path(&self, path: &Path) -> String {
        path.strip_prefix(self.root)
            .ok()
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
            .replace('\\', "/")
    }

    fn record_failure(
        &mut self,
        path: &Path,
        kind: &str,
        error: &std::io::Error,
    ) -> Result<(), String> {
        validate_volume_mount(self.root).map_err(|root_error| {
            format!("File Vault became unavailable during indexing: {root_error}")
        })?;
        validate_marker(self.root, self.registration).map_err(|identity_error| {
            format!("File Vault validation failed during indexing: {identity_error}")
        })?;
        let issue = ScanIssue {
            relative_path: self.relative_path(path),
            kind: kind.to_string(),
            reason: error.to_string(),
        };
        match kind {
            "directory" => self.summary.skipped_directories += 1,
            "file" => {
                self.summary.failed_files += 1;
                self.summary.files_skipped += 1;
            }
            _ => self.summary.failed_entries += 1,
        }
        if self.summary.issues.len() < 20 {
            self.summary.issues.push(issue.clone());
        }
        self.pending.push(PendingIndexWrite::Issue(issue));
        self.flush_if_full()
    }

    fn queue_issue(&mut self, issue: ScanIssue) -> Result<(), String> {
        self.pending.push(PendingIndexWrite::Issue(issue));
        self.flush_if_full()
    }

    fn flush_if_full(&mut self) -> Result<(), String> {
        if self.pending.len() >= INDEX_BATCH_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending);
        let committed_files = pending
            .iter()
            .filter(|write| matches!(write, PendingIndexWrite::File(_)))
            .count() as u64;
        let tx = self
            .db
            .transaction()
            .map_err(|e| format!("Could not begin a catalog indexing batch: {e}"))?;
        for write in pending {
            match write {
                PendingIndexWrite::File(file) => {
                    tx.execute("INSERT INTO files(relative_path,name,extension,size,modified_unix,indexed_at,present,last_seen_run) VALUES(?1,?2,?3,?4,?5,?6,1,?7) ON CONFLICT(relative_path) DO UPDATE SET name=excluded.name,extension=excluded.extension,size=excluded.size,modified_unix=excluded.modified_unix,indexed_at=excluded.indexed_at,present=1,last_seen_run=excluded.last_seen_run",
                    params![file.relative_path, file.name, file.extension, file.size, file.modified_unix, epoch(), self.run_id])
                        .map_err(|e| format!("Could not update the file catalog: {e}"))?;
                }
                PendingIndexWrite::Issue(issue) => {
                    tx.execute(
                        "INSERT INTO scan_issues(run_id,relative_path,kind,reason,recorded_at) VALUES(?1,?2,?3,?4,?5)",
                        params![self.run_id, issue.relative_path, issue.kind, issue.reason, epoch()],
                    )
                    .map_err(|e| format!("Could not record an indexing issue: {e}"))?;
                }
            }
        }
        tx.commit()
            .map_err(|e| format!("Could not commit a catalog indexing batch: {e}"))?;
        self.summary.indexed_files += committed_files;
        Ok(())
    }
}

fn scan_status(summary: &ScanSummary) -> String {
    if summary.skipped_directories + summary.files_skipped + summary.failed_entries > 0 {
        "partial".into()
    } else {
        "complete".into()
    }
}

fn is_excluded_directory_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .map(|name| {
            ["$RECYCLE.BIN", "System Volume Information", ".filemind"]
                .iter()
                .any(|excluded| name.eq_ignore_ascii_case(excluded))
        })
        .unwrap_or(false)
}

#[cfg(windows)]
fn is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn mark_unseen_files(
    db: &mut Connection,
    run_id: i64,
    cancel_requested: &AtomicBool,
) -> Result<bool, String> {
    loop {
        if cancel_requested.load(Ordering::Acquire) {
            return Ok(true);
        }
        let tx = db
            .transaction()
            .map_err(|e| format!("Could not begin catalog reconciliation: {e}"))?;
        let excluded_changed = tx.execute(
            "UPDATE files SET present=0 WHERE file_id IN (
                SELECT f.file_id FROM files f
                WHERE f.present=1 AND EXISTS (
                    SELECT 1 FROM scan_issues i
                    WHERE i.run_id=?1 AND i.kind='excluded_directory'
                      AND (f.relative_path=i.relative_path OR substr(f.relative_path,1,length(i.relative_path)+1)=i.relative_path || '/')
                )
                LIMIT ?2
            )",
            params![run_id, INDEX_BATCH_SIZE as i64],
        )
        .map_err(|e| format!("Could not exclude protected directories from the catalog: {e}"))?;
        let changed = tx.execute(
            "UPDATE files SET present=0 WHERE file_id IN (
                SELECT f.file_id FROM files f
                WHERE f.present=1 AND (f.last_seen_run IS NULL OR f.last_seen_run<>?1)
                  AND NOT EXISTS (
                    SELECT 1 FROM scan_issues i
                    WHERE i.run_id=?1 AND (
                        (i.kind IN ('directory','entry') AND (i.relative_path='' OR f.relative_path=i.relative_path OR substr(f.relative_path,1,length(i.relative_path)+1)=i.relative_path || '/'))
                        OR (i.kind='file' AND f.relative_path=i.relative_path)
                    )
                  )
                  AND NOT EXISTS (
                    SELECT 1 FROM scan_issues i
                    WHERE i.run_id=?1 AND i.kind='excluded_directory'
                      AND (f.relative_path=i.relative_path OR substr(f.relative_path,1,length(i.relative_path)+1)=i.relative_path || '/')
                  )
                LIMIT ?2
            )",
            params![run_id, INDEX_BATCH_SIZE as i64],
        )
        .map_err(|e| format!("Could not reconcile missing catalog entries: {e}"))?;
        tx.commit()
            .map_err(|e| format!("Could not commit catalog reconciliation: {e}"))?;
        if changed == 0 && excluded_changed == 0 {
            return Ok(cancel_requested.load(Ordering::Acquire));
        }
    }
}

fn finish_failed_run(
    db: &Connection,
    run_id: i64,
    files_seen: u64,
    failure: &str,
) -> Result<(), String> {
    db.execute(
        "UPDATE index_runs SET completed_at=?1,status='failed',files_seen=?2 WHERE run_id=?3",
        params![epoch(), files_seen as i64, run_id],
    )
    .map_err(|e| format!("{failure}; additionally, could not mark the indexing run failed: {e}"))?;
    Ok(())
}

fn validate_marker(root: &Path, registration: &Registration) -> Result<(), String> {
    let private = root.join(".filemind");
    let marker_path = private.join("manifest.json");
    let metadata = fs::symlink_metadata(&private).map_err(|e| {
        format!(
            "Could not inspect Filemind identity directory {}: {e}",
            private.display()
        )
    })?;
    if is_link_or_reparse_point(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "Filemind identity directory {} is not a normal directory.",
            private.display()
        ));
    }
    ensure_regular_file(&marker_path)?;
    let marker: Registration =
        serde_json::from_slice(&fs::read(marker_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if marker.volume_id != registration.volume_id
        || marker.serial != registration.serial
        || marker.device_serial != registration.device_serial
    {
        return Err("Volume identity mismatch. No operation was started.".into());
    }
    Ok(())
}

#[tauri::command]
pub fn search_file_vault(
    app: AppHandle,
    state: tauri::State<'_, VaultService>,
    query: String,
    limit: Option<u32>,
) -> Result<Vec<SearchResult>, String> {
    let _operation = state.begin_operation()?;
    let reg = read_registration(&app)?.ok_or("Register a File Vault before searching.")?;
    let volume = discover_volumes()?
        .into_iter()
        .find(|v| {
            v.volume_id.eq_ignore_ascii_case(&reg.volume_id)
                && v.serial == reg.serial
                && device_identity_matches(reg.device_serial.as_deref(), v.device_serial.as_deref())
        })
        .ok_or("File Vault is disconnected.")?;
    validate_marker(Path::new(&volume.mount_path), &reg)?;
    let db = db_for(Path::new(&volume.mount_path))?;
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let pattern = format!("%{}%", query.replace('%', "\\%").replace('_', "\\_"));
    let mut stmt = db.prepare("SELECT relative_path,name,extension,size,modified_unix FROM files WHERE present=1 AND (name LIKE ?1 ESCAPE '\\' COLLATE NOCASE OR relative_path LIKE ?1 ESCAPE '\\' COLLATE NOCASE) ORDER BY CASE WHEN name=?2 COLLATE NOCASE THEN 0 WHEN name LIKE ?3 ESCAPE '\\' COLLATE NOCASE THEN 1 ELSE 2 END,name COLLATE NOCASE LIMIT ?4").map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(
            params![
                pattern,
                query,
                format!("{}%", query.replace('%', "\\%").replace('_', "\\_")),
                limit.unwrap_or(100).clamp(1, 250)
            ],
            |r| {
                Ok(SearchResult {
                    relative_path: r.get(0)?,
                    name: r.get(1)?,
                    extension: r.get(2)?,
                    size: r.get::<_, i64>(3)? as u64,
                    modified_unix: r.get(4)?,
                })
            },
        )
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    relative_path: String,
    name: String,
    extension: String,
    size: u64,
    modified_unix: Option<i64>,
}

#[tauri::command]
pub fn get_file_vault_eject_state(
    state: tauri::State<'_, VaultService>,
) -> Result<EjectWorkflowSnapshot, String> {
    state.workflow_snapshot()
}

#[tauri::command]
pub async fn prepare_file_vault_eject(
    state: tauri::State<'_, VaultService>,
    app: AppHandle,
    request_id: String,
) -> Result<EjectWorkflowSnapshot, String> {
    let service = state.inner().clone();
    let request_id_for_task = request_id.clone();
    let app_for_task = app.clone();
    let task = match tauri::async_runtime::spawn_blocking(move || {
        let progress_service = service.clone();
        let progress_request_id = request_id_for_task.clone();
        let preparation = service.begin_preparation(&request_id_for_task, || {
            progress_service.publish_eject_progress(
                &app_for_task,
                &progress_request_id,
                "preparation_wait_started",
                "Stopping active operations…",
            )
        })?;
        let prepared = prepare_registered_vault(&service, &app, &request_id_for_task)?;
        preparation.commit(prepared)
    })
    .await
    {
        Ok(result) => result,
        Err(error) => Err(format!("File Vault preparation task failed: {error}")),
    };
    if let Err(error) = &task {
        eject_diagnostic(
            &request_id,
            "preparation_failed",
            serde_json::json!({"error": error}),
        );
    }
    task
}

#[tauri::command]
pub async fn confirm_file_vault_eject(
    state: tauri::State<'_, VaultService>,
    app: AppHandle,
    request_id: String,
) -> Result<(), String> {
    let service = state.inner().clone();
    let request_id_for_task = request_id.clone();
    let task = tauri::async_runtime::spawn_blocking(move || {
        let confirmation = service.begin_confirmation(&request_id_for_task)?;
        let prepared = confirmation.prepared.clone();
        let result = run_single_eject_confirmation(
            &request_id_for_task,
            || {
                service.publish_eject_progress(
                    &app,
                    &request_id_for_task,
                    "prepared_identity_revalidation_started",
                    "Revalidating File Vault identity…",
                )?;
                revalidate_prepared_volume(&app, &prepared, &request_id_for_task)
            },
            |volume, request_attempt_number| {
                service
                    .publish_eject_progress(
                        &app,
                        &request_id_for_task,
                        "final_eject_request_started",
                        "Requesting safe ejection…",
                    )
                    .map_err(EjectAttemptError::Failed)?;
                request_windows_eject(
                    &request_id_for_task,
                    request_attempt_number,
                    &volume.volume_id,
                    &volume.mount_path,
                    Some(&prepared.target),
                )
                .map(|_| ())
            },
            |delay| {
                service.publish_eject_progress(
                    &app,
                    &request_id_for_task,
                    "automatic_retry_wait_progress",
                    "Waiting 500 ms before retrying…",
                )?;
                std::thread::sleep(delay);
                Ok(())
            },
            |request_attempt_number| {
                let candidates = discover_volumes().map_err(|error| {
                    eject_diagnostic(
                        &request_id_for_task,
                        "mounted_volume_state_check_failed",
                        serde_json::json!({"error": error}),
                    );
                    format!("Could not verify File Vault removal; it remains prepared: {error}")
                })?;
                let still_mounted = candidates.iter().any(|candidate| {
                    volume_id_matches(&candidate.volume_id, &prepared.registration.volume_id)
                });
                eject_diagnostic(
                    &request_id_for_task,
                    "mounted_volume_state_after_request",
                    serde_json::json!({
                        "requestAttemptNumber": request_attempt_number,
                        "stillMounted": still_mounted,
                        "volumeGuid": prepared.volume.volume_id,
                        "mountPath": prepared.volume.mount_path
                    }),
                );
                Ok(!still_mounted)
            },
        );
        confirmation.finish(result)
    })
    .await
    .map_err(|error| format!("File Vault eject confirmation task failed: {error}"))?;
    task
}

#[tauri::command]
pub fn cancel_file_vault_eject(
    state: tauri::State<'_, VaultService>,
    request_id: String,
) -> Result<(), String> {
    state.cancel_prepared(&request_id)
}

fn prepare_registered_vault(
    service: &VaultService,
    app: &AppHandle,
    request_id: &str,
) -> Result<PreparedEject, String> {
    let registration = read_registration(app)?.ok_or("No File Vault is registered.")?;
    let candidates = discover_volumes()?;
    let volume = find_registered_volume(&registration, &candidates)?;
    eject_diagnostic(
        request_id,
        "registered_volume_identity",
        serde_json::json!({
            "volumeGuid": registration.volume_id,
            "mountPath": volume.mount_path
        }),
    );
    validate_marker(Path::new(&volume.mount_path), &registration)?;
    service.publish_eject_progress(
        app,
        request_id,
        "catalog_flush_started",
        "Saving catalog changes…",
    )?;
    flush_and_release_catalog(&volume, request_id)?;
    service.publish_eject_progress(
        app,
        request_id,
        "resource_release_verification_started",
        "Releasing Filemind access…",
    )?;
    let target =
        resolve_eject_target_identity(&volume.volume_id, &volume.mount_path).map_err(|error| {
            eject_diagnostic(
                request_id,
                "eject_target_resolution_failed",
                serde_json::json!({"error": error}),
            );
            error
        })?;
    eject_diagnostic(
        request_id,
        "windows_mapping_handles_released",
        serde_json::json!({
            "volumeGuid": volume.volume_id,
            "mountPath": volume.mount_path,
            "releasedBeforeConfirmation": true
        }),
    );
    eject_diagnostic(
        request_id,
        "prepared_identity_captured",
        serde_json::json!({
            "volumeGuid": target.volume_guid,
            "mountPath": target.mount_path,
            "physicalDiskNumber": target.physical_disk_number,
            "targetDeviceInstanceId": target.target_device_instance_id
        }),
    );
    Ok(PreparedEject {
        registration,
        volume,
        target,
    })
}

fn flush_and_release_catalog(volume: &VolumeCandidate, request_id: &str) -> Result<(), String> {
    let db = db_for(Path::new(&volume.mount_path))
        .map_err(|error| format!("Could not open the catalog for a safe flush: {error}"))?;
    eject_diagnostic(
        request_id,
        "sqlite_connection_opened_for_flush",
        serde_json::json!({"volumeGuid": volume.volume_id}),
    );
    eject_diagnostic(
        request_id,
        "sqlite_checkpoint_started",
        serde_json::json!({"checkpoint": "TRUNCATE"}),
    );
    let flush_result = (|| -> Result<(i64, i64, i64), String> {
        db.execute_batch("PRAGMA synchronous=FULL; PRAGMA optimize;")
            .map_err(|error| {
                eject_diagnostic(
                    request_id,
                    "sqlite_flush_failed",
                    serde_json::json!({"stage": "flush_preparation", "error": error.to_string()}),
                );
                format!("Catalog flush preparation failed; drive remains connected: {error}")
            })?;
        eject_diagnostic(
            request_id,
            "sqlite_flush_preparation_complete",
            serde_json::json!({"synchronous": "FULL", "optimize": "complete"}),
        );
        let checkpoint: (i64, i64, i64) = db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(|error| {
                eject_diagnostic(
                    request_id,
                    "sqlite_flush_failed",
                    serde_json::json!({"stage": "checkpoint", "error": error.to_string()}),
                );
                format!("Catalog flush failed; drive remains connected: {error}")
            })?;
        eject_diagnostic(
            request_id,
            "sqlite_checkpoint_complete",
            serde_json::json!({
                "busy": checkpoint.0,
                "walFrames": checkpoint.1,
                "checkpointedFrames": checkpoint.2
            }),
        );
        Ok(checkpoint)
    })();
    let close_error = match db.close() {
        Ok(()) => {
            eject_diagnostic(
                request_id,
                "sqlite_connection_released",
                serde_json::json!({"released": true}),
            );
            None
        }
        Err((_connection, error)) => {
            eject_diagnostic(
                request_id,
                "sqlite_connection_release_failed",
                serde_json::json!({"released": false, "error": error.to_string()}),
            );
            Some(error.to_string())
        }
    };
    let (busy, _log_frames, _checkpointed) = match flush_result {
        Ok(result) => result,
        Err(error) => {
            return Err(match close_error {
                Some(close_error) => {
                    format!("{error}; catalog connection release also failed: {close_error}")
                }
                None => error,
            });
        }
    };
    if busy != 0 {
        let error =
            "The File Vault catalog is still in use. Close active work and try preparing again.";
        return Err(match close_error {
            Some(close_error) => {
                format!("{error} Catalog connection release also failed: {close_error}")
            }
            None => error.into(),
        });
    }
    if let Some(error) = close_error {
        return Err(format!(
            "Could not release the File Vault catalog connection; drive remains connected: {error}"
        ));
    }
    eject_diagnostic(
        request_id,
        "filemind_resources_released",
        serde_json::json!({
            "activeOperations": 0,
            "activeSnapshots": 0,
            "sqliteConnectionReleased": true
        }),
    );
    Ok(())
}

fn find_registered_volume(
    registration: &Registration,
    candidates: &[VolumeCandidate],
) -> Result<VolumeCandidate, String> {
    let mut matching = candidates.iter().filter(|candidate| {
        volume_id_matches(&candidate.volume_id, &registration.volume_id)
            && candidate.serial == registration.serial
            && device_identity_matches(
                registration.device_serial.as_deref(),
                candidate.device_serial.as_deref(),
            )
    });
    let volume = matching
        .next()
        .cloned()
        .ok_or("The registered File Vault volume is no longer mounted.")?;
    if matching.next().is_some() {
        return Err("The registered File Vault volume identity is ambiguous.".into());
    }
    Ok(volume)
}

fn same_registration_identity(first: &Registration, current: &Registration) -> bool {
    volume_id_matches(&first.volume_id, &current.volume_id)
        && first.serial == current.serial
        && optional_identity_matches(
            first.device_serial.as_deref(),
            current.device_serial.as_deref(),
        )
}

fn revalidate_prepared_volume(
    app: &AppHandle,
    prepared: &PreparedEject,
    request_id: &str,
) -> Result<VolumeCandidate, String> {
    let registration = read_registration(app)
        .map_err(|error| format!("Could not reread File Vault registration: {error}"))?
        .ok_or("File Vault registration disappeared; eject was aborted.")?;
    if !same_registration_identity(&prepared.registration, &registration) {
        return Err("File Vault registration changed after preparation; eject was aborted.".into());
    }
    let candidates = discover_volumes()
        .map_err(|error| format!("Could not revalidate the mounted File Vault: {error}"))?;
    let volume = find_registered_volume(&registration, &candidates)?;
    if !same_mounted_volume_identity(&prepared.volume, &volume) {
        return Err(
            "The registered volume GUID, physical volume identity, or mount path changed after preparation; eject was aborted."
                .into(),
        );
    }
    validate_marker(Path::new(&volume.mount_path), &registration)
        .map_err(|error| format!("File Vault identity marker revalidation failed: {error}"))?;
    eject_diagnostic(
        request_id,
        "prepared_volume_identity_revalidated",
        serde_json::json!({
            "volumeGuid": volume.volume_id,
            "mountPath": volume.mount_path,
            "matchesPreparation": true
        }),
    );
    Ok(volume)
}

fn run_single_eject_confirmation<T>(
    request_id: &str,
    mut validate: impl FnMut() -> Result<T, String>,
    mut request: impl FnMut(T, u8) -> Result<(), EjectAttemptError>,
    mut wait_before_retry: impl FnMut(Duration) -> Result<(), String>,
    mut verify_removed: impl FnMut(u8) -> Result<bool, String>,
) -> Result<(), String> {
    for request_attempt_number in 1..=MAX_EJECT_REQUESTS_PER_CONFIRMATION {
        let validated = validate()?;
        match request(validated, request_attempt_number) {
            Ok(()) => {
                if verify_removed(request_attempt_number)? {
                    return Ok(());
                }
                return Err(
                    "Windows accepted the safe-eject request, but the registered volume is still mounted. File Vault remains prepared and connected."
                        .into(),
                );
            }
            Err(error)
                if request_attempt_number < MAX_EJECT_REQUESTS_PER_CONFIRMATION
                    && error.is_remove_vetoed() =>
            {
                eject_diagnostic(
                    request_id,
                    "automatic_retry_scheduled_after_veto",
                    serde_json::json!({
                        "configManagerResult": CR_REMOVE_VETOED_CODE,
                        "requestAttemptNumber": request_attempt_number,
                        "nextRequestAttemptNumber": request_attempt_number + 1,
                        "maximumRequestsPerConfirmation": MAX_EJECT_REQUESTS_PER_CONFIRMATION
                    }),
                );
                eject_diagnostic(
                    request_id,
                    "automatic_retry_wait_started",
                    serde_json::json!({
                        "configuredWaitMs": EJECT_RETRY_DELAY.as_millis(),
                        "requestAttemptNumber": request_attempt_number
                    }),
                );
                wait_before_retry(EJECT_RETRY_DELAY)?;
                eject_diagnostic(
                    request_id,
                    "automatic_retry_wait_completed",
                    serde_json::json!({
                        "configuredWaitMs": EJECT_RETRY_DELAY.as_millis(),
                        "nextRequestAttemptNumber": request_attempt_number + 1
                    }),
                );
            }
            Err(error) => return Err(error.message()),
        }
    }
    unreachable!("bounded eject request loop must return after at most two attempts")
}

#[cfg(not(windows))]
fn discover_volumes() -> Result<Vec<VolumeCandidate>, String> {
    Ok(Vec::new())
}

#[cfg(not(windows))]
fn resolve_eject_target_identity(
    _volume_id: &str,
    _mount_path: &str,
) -> Result<EjectTargetIdentity, String> {
    Err("Safe eject preparation is available only in the Windows desktop build.".into())
}

#[cfg(not(windows))]
fn request_windows_eject(
    request_id: &str,
    attempt_number: u8,
    volume_id: &str,
    mount_path: &str,
    _expected_target: Option<&EjectTargetIdentity>,
) -> Result<EjectTargetIdentity, EjectAttemptError> {
    eject_diagnostic(
        request_id,
        "windows_eject_unavailable",
        serde_json::json!({
            "attemptNumber": attempt_number,
            "volumeGuid": volume_id,
            "mountPath": mount_path
        }),
    );
    Err(EjectAttemptError::Failed(
        "Safe eject is available only in the Windows desktop build.".into(),
    ))
}

#[cfg(windows)]
fn discover_volumes() -> Result<Vec<VolumeCandidate>, String> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
        GetVolumeNameForVolumeMountPointW,
    };
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err("Windows could not enumerate mounted volumes.".into());
    }
    let mut out = Vec::new();
    for index in 0..26 {
        if mask & (1 << index) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + index as u8) as char);
        let root_w = wide(&root);
        let drive_type = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        let device_serial = disk_device_serial(index);
        if drive_type != DRIVE_REMOVABLE && (drive_type != DRIVE_FIXED || device_serial.is_none()) {
            continue;
        }
        let mut volume = [0u16; 128];
        if unsafe {
            GetVolumeNameForVolumeMountPointW(
                root_w.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            )
        } == 0
        {
            continue;
        }
        let volume_id = String::from_utf16_lossy(&volume)
            .trim_end_matches('\0')
            .trim_end_matches('\\')
            .to_ascii_lowercase();
        let mut label = [0u16; 261];
        let mut serial = 0u32;
        if unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                &mut serial,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        } == 0
        {
            continue;
        }
        let label = String::from_utf16_lossy(&label)
            .trim_end_matches('\0')
            .to_string();
        let mut free = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        unsafe {
            GetDiskFreeSpaceExW(root_w.as_ptr(), &mut free, &mut total, &mut total_free);
        }
        out.push(VolumeCandidate {
            volume_id,
            serial,
            device_serial,
            label,
            mount_path: root,
            total_bytes: total,
            free_bytes: total_free,
        });
    }
    Ok(out)
}

#[cfg(windows)]
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn disk_device_serial(letter_index: u32) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            OPEN_EXISTING,
        },
        System::{
            IO::DeviceIoControl,
            Ioctl::{
                IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR,
                STORAGE_PROPERTY_QUERY, StorageDeviceProperty, VOLUME_DISK_EXTENTS,
            },
        },
    };
    let root = format!("\\\\.\\{}:", (b'A' + letter_index as u8) as char);
    let root_w = wide(&root);
    let volume = unsafe {
        CreateFileW(
            root_w.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if volume == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut extents = [0u64; 8];
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            volume,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            std::ptr::null(),
            0,
            extents.as_mut_ptr().cast(),
            std::mem::size_of_val(&extents) as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        CloseHandle(volume);
    }
    if ok == 0 || returned < std::mem::size_of::<VOLUME_DISK_EXTENTS>() as u32 {
        return None;
    }
    let extents = extents.as_ptr().cast::<VOLUME_DISK_EXTENTS>();
    if unsafe { (*extents).NumberOfDiskExtents } == 0 {
        return None;
    }
    let disk_number = unsafe { (*extents).Extents[0].DiskNumber };
    let path_w = wide(&format!("\\\\.\\PhysicalDrive{disk_number}"));
    let disk = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if disk == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut query = STORAGE_PROPERTY_QUERY::default();
    query.PropertyId = StorageDeviceProperty;
    query.QueryType = PropertyStandardQuery;
    let mut descriptor = [0u64; 64];
    let ok = unsafe {
        DeviceIoControl(
            disk,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const STORAGE_PROPERTY_QUERY).cast(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            descriptor.as_mut_ptr().cast(),
            std::mem::size_of_val(&descriptor) as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        CloseHandle(disk);
    }
    if ok == 0 || returned < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() as u32 {
        return None;
    }
    let descriptor = descriptor.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>();
    let bus = unsafe { (*descriptor).BusType };
    if bus != 7 && bus != 4 {
        return None;
    }
    let offset = unsafe { (*descriptor).SerialNumberOffset as usize };
    if offset == 0 || offset >= returned as usize {
        return Some(String::new());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(
            descriptor.cast::<u8>().add(offset),
            returned as usize - offset,
        )
    };
    let serial = bytes
        .iter()
        .take_while(|b| **b != 0)
        .copied()
        .collect::<Vec<_>>();
    let serial = String::from_utf8_lossy(&serial).trim().to_string();
    Some(serial)
}

#[cfg(windows)]
fn resolve_eject_target_identity(
    volume_id: &str,
    mount_path: &str,
) -> Result<EjectTargetIdentity, String> {
    windows_safe_eject::resolve_target_identity(volume_id, mount_path)
}

#[cfg(windows)]
fn request_windows_eject(
    request_id: &str,
    attempt_number: u8,
    volume_id: &str,
    mount_path: &str,
    expected_target: Option<&EjectTargetIdentity>,
) -> Result<EjectTargetIdentity, EjectAttemptError> {
    windows_safe_eject::request(
        request_id,
        attempt_number,
        volume_id,
        mount_path,
        expected_target,
    )
}

fn unique_disk_number(extents: &[u32]) -> Result<u32, &'static str> {
    let Some(first) = extents.first().copied() else {
        return Err("the volume has no physical disk extents");
    };
    if extents.iter().any(|disk_number| *disk_number != first) {
        return Err("the volume spans multiple physical disks");
    }
    Ok(first)
}

#[cfg(windows)]
mod windows_safe_eject {
    use super::{
        CR_REMOVE_VETOED_CODE, EjectAttemptError, EjectTargetIdentity,
        MAX_EJECT_REQUESTS_PER_CONFIRMATION, unique_disk_number, wide,
    };
    use std::{collections::HashSet, mem, ptr};
    use windows_sys::{
        Win32::{
            Devices::DeviceAndDriverInstallation::{
                CM_DEVCAP_EJECTSUPPORTED, CM_Get_DevNode_Status, CM_Get_Device_IDW, CM_Get_Parent,
                CM_REMOVAL_POLICY_EXPECT_ORDERLY_REMOVAL,
                CM_REMOVAL_POLICY_EXPECT_SURPRISE_REMOVAL, CM_Request_Device_EjectW,
                CR_NO_SUCH_DEVNODE, CR_SUCCESS, DIGCF_ALLCLASSES, DIGCF_DEVICEINTERFACE,
                DIGCF_PRESENT, PNP_VetoAlreadyRemoved, PNP_VetoDevice, PNP_VetoDriver,
                PNP_VetoIllegalDeviceRequest, PNP_VetoInsufficientPower,
                PNP_VetoInsufficientRights, PNP_VetoLegacyDevice, PNP_VetoLegacyDriver,
                PNP_VetoNonDisableable, PNP_VetoOutstandingOpen, PNP_VetoPendingClose,
                PNP_VetoTypeUnknown, PNP_VetoWindowsApp, PNP_VetoWindowsService,
                SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
                SPDRP_CAPABILITIES, SPDRP_REMOVAL_POLICY, SetupDiDestroyDeviceInfoList,
                SetupDiEnumDeviceInfo, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
                SetupDiGetDeviceInterfaceDetailW, SetupDiGetDeviceRegistryPropertyW,
            },
            Foundation::{
                CloseHandle, ERROR_NO_MORE_ITEMS, GetLastError, HWND, INVALID_HANDLE_VALUE,
            },
            Storage::FileSystem::{
                CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetVolumeNameForVolumeMountPointW,
                IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
            },
            System::{
                IO::DeviceIoControl,
                Ioctl::{
                    DISK_EXTENT, IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY,
                    PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER,
                    STORAGE_PROPERTY_QUERY, StorageDeviceProperty, VOLUME_DISK_EXTENTS,
                },
            },
        },
        core::GUID,
    };

    const MAX_VOLUME_EXTENTS_BUFFER: usize = 1024 * 1024;
    const MAX_PNP_DEPTH: usize = 32;

    #[allow(non_upper_case_globals)]
    fn veto_reason(veto_type: i32) -> &'static str {
        match veto_type {
            PNP_VetoTypeUnknown => "unknown reason",
            PNP_VetoLegacyDevice => "the device does not support safe removal",
            PNP_VetoPendingClose => "a device close operation is still pending",
            PNP_VetoWindowsApp => "a Windows application vetoed removal",
            PNP_VetoWindowsService => "a Windows service vetoed removal",
            PNP_VetoOutstandingOpen => "open handles are preventing removal",
            PNP_VetoDevice => "the device rejected removal",
            PNP_VetoDriver => "the device driver rejected removal",
            PNP_VetoIllegalDeviceRequest => "the device does not support this removal request",
            PNP_VetoInsufficientPower => "there is insufficient power for removal",
            PNP_VetoNonDisableable => "the device cannot be disabled",
            PNP_VetoLegacyDriver => "a legacy driver does not support removal",
            PNP_VetoInsufficientRights => "the caller has insufficient privileges",
            PNP_VetoAlreadyRemoved => "the device has already been removed",
            _ => "unrecognized veto type",
        }
    }

    #[derive(Debug)]
    pub(super) struct MappingFailure {
        stage: &'static str,
        win_error: Option<u32>,
        diagnostics: String,
    }

    impl MappingFailure {
        fn new(
            stage: &'static str,
            win_error: Option<u32>,
            diagnostics: impl Into<String>,
        ) -> Self {
            Self {
                stage,
                win_error,
                diagnostics: diagnostics.into(),
            }
        }

        fn ui_message(&self) -> String {
            let code = self
                .win_error
                .map(|code| format!(" (Windows error {code})"))
                .unwrap_or_default();
            format!(
                "Could not safely map File Vault during {}{}. No eject was attempted.",
                self.stage, code
            )
        }
    }

    #[derive(Debug)]
    struct DiskInterface {
        device_number: u32,
        devinst: u32,
        path: String,
    }

    #[derive(Debug)]
    struct PnpNode {
        devinst: u32,
        id: String,
        capabilities: Option<u32>,
        removal_policy: Option<u32>,
    }

    impl PnpNode {
        fn reports_ejectable(&self) -> bool {
            self.capabilities
                .map(|caps| caps & CM_DEVCAP_EJECTSUPPORTED != 0)
                .unwrap_or(false)
                || matches!(
                    self.removal_policy,
                    Some(
                        CM_REMOVAL_POLICY_EXPECT_ORDERLY_REMOVAL
                            | CM_REMOVAL_POLICY_EXPECT_SURPRISE_REMOVAL
                    )
                )
        }
    }

    #[derive(Debug)]
    pub(super) struct EjectTarget {
        devinst: u32,
        device_id: String,
        volume_id: String,
        mount_path: String,
        disk_number: u32,
        physical_disk_path: String,
        removable_media: Option<bool>,
    }

    fn normalize_volume_id(id: &str) -> String {
        id.trim_end_matches('\\').to_ascii_lowercase()
    }

    fn mapping_failure(
        stage: &'static str,
        error: Option<u32>,
        volume_id: &str,
        mount_path: &str,
        details: impl AsRef<str>,
    ) -> MappingFailure {
        MappingFailure::new(
            stage,
            error,
            format!(
                "volume_guid={volume_id}; mount_path={mount_path}; {}",
                details.as_ref()
            ),
        )
    }

    fn open_device(
        path: &str,
        stage: &'static str,
        volume_id: &str,
        mount_path: &str,
    ) -> Result<*mut std::ffi::c_void, MappingFailure> {
        let path_w = wide(path);
        let handle = unsafe {
            CreateFileW(
                path_w.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(mapping_failure(
                stage,
                Some(unsafe { GetLastError() }),
                volume_id,
                mount_path,
                format!("device_path={path}"),
            ));
        }
        Ok(handle)
    }

    fn query_storage_device_number(
        handle: *mut std::ffi::c_void,
        path: &str,
        stage: &'static str,
        volume_id: &str,
        mount_path: &str,
    ) -> Result<u32, MappingFailure> {
        let mut number = STORAGE_DEVICE_NUMBER::default();
        let mut returned = 0u32;
        if unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_GET_DEVICE_NUMBER,
                ptr::null(),
                0,
                (&mut number as *mut STORAGE_DEVICE_NUMBER).cast(),
                mem::size_of::<STORAGE_DEVICE_NUMBER>() as u32,
                &mut returned,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(mapping_failure(
                stage,
                Some(unsafe { GetLastError() }),
                volume_id,
                mount_path,
                format!("device_path={path}; IOCTL_STORAGE_GET_DEVICE_NUMBER failed"),
            ));
        }
        if returned < mem::size_of::<STORAGE_DEVICE_NUMBER>() as u32 {
            return Err(mapping_failure(
                stage,
                None,
                volume_id,
                mount_path,
                format!("device_path={path}; device-number response was truncated"),
            ));
        }
        Ok(number.DeviceNumber)
    }

    fn volume_disk_extents(volume_id: &str, mount_path: &str) -> Result<Vec<u32>, MappingFailure> {
        let root = mount_path.trim_end_matches(['\\', '/']);
        if root.len() != 2 || !root.as_bytes()[0].is_ascii_alphabetic() || !root.ends_with(':') {
            return Err(mapping_failure(
                "validating the mounted volume path",
                None,
                volume_id,
                mount_path,
                "the current mount is not a drive-letter root",
            ));
        }
        let root_path = format!("{root}\\");
        let root_w = wide(&root_path);
        let mut current_volume = [0u16; 128];
        if unsafe {
            GetVolumeNameForVolumeMountPointW(
                root_w.as_ptr(),
                current_volume.as_mut_ptr(),
                current_volume.len() as u32,
            )
        } == 0
        {
            return Err(mapping_failure(
                "resolving the current volume GUID",
                Some(unsafe { GetLastError() }),
                volume_id,
                mount_path,
                format!("mount_path={root_path}"),
            ));
        }
        let current_volume = String::from_utf16_lossy(&current_volume)
            .trim_end_matches('\0')
            .to_string();
        if normalize_volume_id(&current_volume) != normalize_volume_id(volume_id) {
            return Err(mapping_failure(
                "verifying the registered volume identity",
                None,
                volume_id,
                mount_path,
                format!("Windows currently resolves this mount to {current_volume}"),
            ));
        }

        let volume_device_path = format!("\\\\.\\{root}");
        let volume = open_device(
            &volume_device_path,
            "opening the registered volume",
            volume_id,
            mount_path,
        )?;
        let result = (|| {
            let mut capacity = mem::size_of::<VOLUME_DISK_EXTENTS>().max(256);
            loop {
                let mut output = vec![0u64; capacity.div_ceil(mem::size_of::<u64>())];
                let mut returned = 0u32;
                let success = unsafe {
                    DeviceIoControl(
                        volume,
                        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
                        ptr::null(),
                        0,
                        output.as_mut_ptr().cast(),
                        (output.len() * mem::size_of::<u64>()) as u32,
                        &mut returned,
                        ptr::null_mut(),
                    )
                };
                if success == 0 {
                    let error = unsafe { GetLastError() };
                    if (error == 122 || error == 234) && capacity < MAX_VOLUME_EXTENTS_BUFFER {
                        capacity = (capacity * 2).min(MAX_VOLUME_EXTENTS_BUFFER);
                        continue;
                    }
                    return Err(mapping_failure(
                        "reading the volume's physical disk extents",
                        Some(error),
                        volume_id,
                        mount_path,
                        format!("volume_device_path={volume_device_path}"),
                    ));
                }

                if returned < mem::offset_of!(VOLUME_DISK_EXTENTS, Extents) as u32 {
                    return Err(mapping_failure(
                        "reading the volume's physical disk extents",
                        None,
                        volume_id,
                        mount_path,
                        "Windows returned a truncated disk-extent structure",
                    ));
                }
                let extents = output.as_ptr().cast::<VOLUME_DISK_EXTENTS>();
                let count = unsafe { (*extents).NumberOfDiskExtents as usize };
                let extent_bytes = count
                    .checked_mul(mem::size_of::<DISK_EXTENT>())
                    .and_then(|size| {
                        mem::offset_of!(VOLUME_DISK_EXTENTS, Extents).checked_add(size)
                    })
                    .ok_or_else(|| {
                        mapping_failure(
                            "validating the volume's physical disk extents",
                            None,
                            volume_id,
                            mount_path,
                            "the extent count overflowed",
                        )
                    })?;
                if count == 0 || extent_bytes > returned as usize {
                    return Err(mapping_failure(
                        "reading the volume's physical disk extents",
                        None,
                        volume_id,
                        mount_path,
                        format!(
                            "invalid extent response: count={count}, returned_bytes={returned}"
                        ),
                    ));
                }
                let extents = unsafe {
                    std::slice::from_raw_parts(
                        (output
                            .as_ptr()
                            .cast::<u8>()
                            .add(mem::offset_of!(VOLUME_DISK_EXTENTS, Extents)))
                        .cast::<DISK_EXTENT>(),
                        count,
                    )
                };
                let disk_numbers = extents
                    .iter()
                    .map(|extent| extent.DiskNumber)
                    .collect::<Vec<_>>();
                unique_disk_number(&disk_numbers).map_err(|reason| {
                    mapping_failure(
                        "verifying a single physical disk",
                        None,
                        volume_id,
                        mount_path,
                        format!("disk_numbers={disk_numbers:?}; {reason}"),
                    )
                })?;
                break Ok(disk_numbers);
            }
        })();
        unsafe {
            CloseHandle(volume);
        }
        result
    }

    fn physical_disk_identity(
        disk_number: u32,
        volume_id: &str,
        mount_path: &str,
    ) -> Result<(String, Option<bool>), MappingFailure> {
        let path = format!("\\\\.\\PhysicalDrive{disk_number}");
        let disk = open_device(&path, "opening the physical disk", volume_id, mount_path)?;
        let result = (|| {
            let actual_number = query_storage_device_number(
                disk,
                &path,
                "verifying the physical disk number",
                volume_id,
                mount_path,
            )?;
            if actual_number != disk_number {
                return Err(mapping_failure(
                    "verifying the physical disk number",
                    None,
                    volume_id,
                    mount_path,
                    format!(
                        "extent_disk_number={disk_number}; device_number={actual_number}; device_path={path}"
                    ),
                ));
            }

            let mut query = STORAGE_PROPERTY_QUERY::default();
            query.PropertyId = StorageDeviceProperty;
            query.QueryType = PropertyStandardQuery;
            let mut descriptor_buffer = [0u64; 64];
            let mut returned = 0u32;
            let descriptor = if unsafe {
                DeviceIoControl(
                    disk,
                    IOCTL_STORAGE_QUERY_PROPERTY,
                    (&query as *const STORAGE_PROPERTY_QUERY).cast(),
                    mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                    descriptor_buffer.as_mut_ptr().cast(),
                    mem::size_of_val(&descriptor_buffer) as u32,
                    &mut returned,
                    ptr::null_mut(),
                )
            } != 0
                && returned >= mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() as u32
            {
                Some(unsafe {
                    (*descriptor_buffer
                        .as_ptr()
                        .cast::<STORAGE_DEVICE_DESCRIPTOR>())
                    .RemovableMedia
                })
            } else {
                None
            };
            Ok((path, descriptor))
        })();
        unsafe {
            CloseHandle(disk);
        }
        result
    }

    fn enumerate_disk_interfaces(
        volume_id: &str,
        mount_path: &str,
    ) -> Result<Vec<DiskInterface>, MappingFailure> {
        let guid = GUID {
            data1: 0x53f56307,
            data2: 0xb6bf,
            data3: 0x11d0,
            data4: [0x94, 0xf2, 0x00, 0xa0, 0xc9, 0x1e, 0xfb, 0x8b],
        };
        let set = unsafe {
            SetupDiGetClassDevsW(
                &guid,
                ptr::null(),
                HWND::default(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if set == INVALID_HANDLE_VALUE as isize {
            return Err(mapping_failure(
                "enumerating physical disk interfaces",
                Some(unsafe { GetLastError() }),
                volume_id,
                mount_path,
                "SetupDiGetClassDevsW failed for GUID_DEVINTERFACE_DISK",
            ));
        }

        let result = (|| {
            let mut disks = Vec::new();
            for index in 0..4096 {
                let mut interface = SP_DEVICE_INTERFACE_DATA {
                    cbSize: mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..Default::default()
                };
                if unsafe {
                    SetupDiEnumDeviceInterfaces(set, ptr::null(), &guid, index, &mut interface)
                } == 0
                {
                    let error = unsafe { GetLastError() };
                    if error == ERROR_NO_MORE_ITEMS {
                        break;
                    }
                    return Err(mapping_failure(
                        "enumerating physical disk interfaces",
                        Some(error),
                        volume_id,
                        mount_path,
                        format!("interface_index={index}"),
                    ));
                }
                let mut required = 0u32;
                unsafe {
                    SetupDiGetDeviceInterfaceDetailW(
                        set,
                        &interface,
                        ptr::null_mut(),
                        0,
                        &mut required,
                        ptr::null_mut(),
                    );
                }
                if required < mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
                    return Err(mapping_failure(
                        "reading a physical disk interface",
                        None,
                        volume_id,
                        mount_path,
                        format!("interface_index={index}; returned_size={required}"),
                    ));
                }
                let mut bytes = vec![0u64; (required as usize).div_ceil(mem::size_of::<u64>())];
                let detail = bytes
                    .as_mut_ptr()
                    .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                unsafe {
                    (*detail).cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                }
                let mut info = SP_DEVINFO_DATA {
                    cbSize: mem::size_of::<SP_DEVINFO_DATA>() as u32,
                    ..Default::default()
                };
                if unsafe {
                    SetupDiGetDeviceInterfaceDetailW(
                        set,
                        &interface,
                        detail,
                        required,
                        ptr::null_mut(),
                        &mut info,
                    )
                } == 0
                {
                    return Err(mapping_failure(
                        "reading a physical disk interface",
                        Some(unsafe { GetLastError() }),
                        volume_id,
                        mount_path,
                        format!("interface_index={index}"),
                    ));
                }
                let path_ptr = unsafe { (*detail).DevicePath.as_ptr() };
                let mut path_len = 0usize;
                unsafe {
                    while *path_ptr.add(path_len) != 0 {
                        path_len += 1;
                    }
                }
                let path = String::from_utf16_lossy(unsafe {
                    std::slice::from_raw_parts(path_ptr, path_len)
                });
                let handle = open_device(
                    &path,
                    "opening a physical disk interface",
                    volume_id,
                    mount_path,
                )?;
                let device_number = query_storage_device_number(
                    handle,
                    &path,
                    "reading a physical disk interface number",
                    volume_id,
                    mount_path,
                );
                unsafe {
                    CloseHandle(handle);
                }
                disks.push(DiskInterface {
                    device_number: device_number?,
                    devinst: info.DevInst,
                    path,
                });
            }
            if disks.is_empty() {
                return Err(mapping_failure(
                    "enumerating physical disk interfaces",
                    None,
                    volume_id,
                    mount_path,
                    "Windows returned no present disk interfaces",
                ));
            }
            Ok(disks)
        })();
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(set);
        }
        result
    }

    fn registry_dword(set: isize, info: &SP_DEVINFO_DATA, property: u32) -> Option<u32> {
        let mut value = 0u32;
        let mut required = 0u32;
        let success = unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                set,
                info,
                property,
                ptr::null_mut(),
                (&mut value as *mut u32).cast(),
                mem::size_of::<u32>() as u32,
                &mut required,
            )
        };
        (success != 0 && required >= mem::size_of::<u32>() as u32).then_some(value)
    }

    fn node_properties(devinst: u32) -> (Option<u32>, Option<u32>) {
        let set = unsafe {
            SetupDiGetClassDevsW(
                ptr::null(),
                ptr::null(),
                HWND::default(),
                DIGCF_ALLCLASSES | DIGCF_PRESENT,
            )
        };
        if set == INVALID_HANDLE_VALUE as isize {
            return (None, None);
        }
        let mut result = (None, None);
        for index in 0..4096 {
            let mut info = SP_DEVINFO_DATA {
                cbSize: mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if unsafe { SetupDiEnumDeviceInfo(set, index, &mut info) } == 0 {
                break;
            }
            if info.DevInst == devinst {
                result = (
                    registry_dword(set, &info, SPDRP_CAPABILITIES),
                    registry_dword(set, &info, SPDRP_REMOVAL_POLICY),
                );
                break;
            }
        }
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(set);
        }
        result
    }

    fn pnp_chain(
        start: u32,
        volume_id: &str,
        mount_path: &str,
    ) -> Result<Vec<PnpNode>, MappingFailure> {
        let mut nodes = Vec::new();
        let mut current = start;
        let mut visited = HashSet::new();
        for _ in 0..MAX_PNP_DEPTH {
            if !visited.insert(current) {
                return Err(mapping_failure(
                    "walking the PnP parent hierarchy",
                    None,
                    volume_id,
                    mount_path,
                    "Windows returned a cyclic parent chain",
                ));
            }
            let mut id_buffer = [0u16; 512];
            let rc = unsafe {
                CM_Get_Device_IDW(current, id_buffer.as_mut_ptr(), id_buffer.len() as u32, 0)
            };
            if rc != CR_SUCCESS {
                return Err(mapping_failure(
                    "reading a PnP device instance ID",
                    Some(rc),
                    volume_id,
                    mount_path,
                    format!("devinst={current}"),
                ));
            }
            let id = String::from_utf16_lossy(&id_buffer)
                .trim_end_matches('\0')
                .to_string();
            let (capabilities, removal_policy) = node_properties(current);
            nodes.push(PnpNode {
                devinst: current,
                id: id.clone(),
                capabilities,
                removal_policy,
            });
            let mut parent = 0u32;
            let rc = unsafe { CM_Get_Parent(&mut parent, current, 0) };
            if rc == CR_NO_SUCH_DEVNODE || (rc == CR_SUCCESS && parent == 0) {
                break;
            }
            if rc != CR_SUCCESS {
                return Err(mapping_failure(
                    "walking the PnP parent hierarchy",
                    Some(rc),
                    volume_id,
                    mount_path,
                    format!("device_id={id}; devinst={current}"),
                ));
            }
            current = parent;
        }
        Ok(nodes)
    }

    fn is_descendant_or_same(
        mut node: u32,
        ancestor: u32,
        volume_id: &str,
        mount_path: &str,
    ) -> Result<bool, MappingFailure> {
        let mut visited = HashSet::new();
        for _ in 0..MAX_PNP_DEPTH {
            if node == ancestor {
                return Ok(true);
            }
            if !visited.insert(node) {
                return Err(mapping_failure(
                    "verifying the eject target's disk ownership",
                    None,
                    volume_id,
                    mount_path,
                    "Windows returned a cyclic PnP parent chain",
                ));
            }
            let mut parent = 0u32;
            let rc = unsafe { CM_Get_Parent(&mut parent, node, 0) };
            if rc == CR_NO_SUCH_DEVNODE || (rc == CR_SUCCESS && parent == 0) {
                return Ok(false);
            }
            if rc != CR_SUCCESS {
                return Err(mapping_failure(
                    "verifying the eject target's disk ownership",
                    Some(rc),
                    volume_id,
                    mount_path,
                    format!("devinst={node}"),
                ));
            }
            node = parent;
        }
        Err(mapping_failure(
            "verifying the eject target's disk ownership",
            None,
            volume_id,
            mount_path,
            format!("PnP parent chain exceeded {MAX_PNP_DEPTH} nodes"),
        ))
    }

    fn select_eject_target(chain: &[PnpNode]) -> Option<&PnpNode> {
        chain
            .iter()
            .skip(1)
            .find(|node| {
                node.id
                    .get(..8)
                    .map(|prefix| prefix.eq_ignore_ascii_case("USB\\VID_"))
                    .unwrap_or(false)
                    && node.reports_ejectable()
            })
            .or_else(|| {
                chain.first().filter(|node| {
                    let id = node.id.to_ascii_uppercase();
                    (id.starts_with("USBSTOR\\") || id.starts_with("SCSI\\DISK&"))
                        && node.reports_ejectable()
                })
            })
    }

    pub(super) fn resolve_target(
        volume_id: &str,
        mount_path: &str,
    ) -> Result<EjectTarget, MappingFailure> {
        let extents = volume_disk_extents(volume_id, mount_path)?;
        let disk_number = unique_disk_number(&extents).map_err(|reason| {
            mapping_failure(
                "verifying a single physical disk",
                None,
                volume_id,
                mount_path,
                format!("disk_numbers={extents:?}; {reason}"),
            )
        })?;
        let (physical_disk_path, removable_media) =
            physical_disk_identity(disk_number, volume_id, mount_path)?;
        let disks = enumerate_disk_interfaces(volume_id, mount_path)?;
        let matching = disks
            .iter()
            .filter(|disk| disk.device_number == disk_number)
            .collect::<Vec<_>>();
        let devinsts = matching
            .iter()
            .map(|disk| disk.devinst)
            .collect::<HashSet<_>>();
        if devinsts.len() != 1 {
            let matching_paths = matching
                .iter()
                .map(|disk| disk.path.as_str())
                .collect::<Vec<_>>();
            return Err(mapping_failure(
                "matching the physical disk to a PnP device",
                None,
                volume_id,
                mount_path,
                format!(
                    "disk_number={disk_number}; physical_disk_path={physical_disk_path}; matching_pnp_devices={}; interface_paths={matching_paths:?}",
                    devinsts.len(),
                ),
            ));
        }
        let disk_devinst = *devinsts.iter().next().expect("one matched device");
        let chain = pnp_chain(disk_devinst, volume_id, mount_path)?;
        let Some(target) = select_eject_target(&chain) else {
            return Err(mapping_failure(
                "selecting an ejectable PnP device",
                None,
                volume_id,
                mount_path,
                format!(
                    "disk_number={disk_number}; physical_disk_path={physical_disk_path}; removable_media={removable_media:?}; pnp_chain={chain:#?}"
                ),
            ));
        };
        let mut child_disks = HashSet::new();
        for disk in &disks {
            if is_descendant_or_same(disk.devinst, target.devinst, volume_id, mount_path)? {
                child_disks.insert(disk.device_number);
            }
        }
        if child_disks.len() != 1 || !child_disks.contains(&disk_number) {
            return Err(mapping_failure(
                "verifying the eject target's disk ownership",
                None,
                volume_id,
                mount_path,
                format!(
                    "target_pnp_id={}; target_disk_numbers={child_disks:?}; registered_disk_number={disk_number}; pnp_chain={chain:#?}",
                    target.id
                ),
            ));
        }
        Ok(EjectTarget {
            devinst: target.devinst,
            device_id: target.id.clone(),
            volume_id: volume_id.to_string(),
            mount_path: mount_path.to_string(),
            disk_number,
            physical_disk_path,
            removable_media,
        })
    }

    pub(super) fn resolve_target_identity(
        volume_id: &str,
        mount_path: &str,
    ) -> Result<EjectTargetIdentity, String> {
        let target = resolve_target(volume_id, mount_path).map_err(|error| error.ui_message())?;
        Ok(EjectTargetIdentity {
            volume_guid: target.volume_id,
            mount_path: target.mount_path,
            physical_disk_number: target.disk_number,
            target_device_instance_id: target.device_id,
        })
    }

    fn log_device_state(request_id: &str, attempt_number: u8, event: &str, devinst: u32) {
        let mut status = 0u32;
        let mut problem = 0u32;
        let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0) };
        super::eject_diagnostic(
            request_id,
            event,
            serde_json::json!({
                "attemptNumber": attempt_number,
                "configManagerResult": result,
                "devicePresentInConfigManager": result == CR_SUCCESS,
                "statusFlags": if result == CR_SUCCESS { Some(status) } else { None },
                "problemCode": if result == CR_SUCCESS { Some(problem) } else { None }
            }),
        );
    }

    pub(super) fn request(
        request_id: &str,
        attempt_number: u8,
        volume_id: &str,
        mount_path: &str,
        expected_target: Option<&EjectTargetIdentity>,
    ) -> Result<EjectTargetIdentity, EjectAttemptError> {
        super::eject_diagnostic(
            request_id,
            "eject_attempt_started",
            serde_json::json!({
                "attemptNumber": attempt_number,
                "volumeGuid": volume_id,
                "mountPath": mount_path,
                "maximumRequestsPerConfirmation": MAX_EJECT_REQUESTS_PER_CONFIRMATION
            }),
        );
        let is_prepared_confirmation = expected_target.is_some();
        let target = resolve_target(volume_id, mount_path).map_err(|error| {
            super::eject_diagnostic(
                request_id,
                "eject_target_resolution_failed",
                serde_json::json!({
                    "attemptNumber": attempt_number,
                    "stage": error.stage,
                    "windowsError": error.win_error,
                    "diagnostics": error.diagnostics
                }),
            );
            let message = error.ui_message();
            if is_prepared_confirmation {
                super::eject_diagnostic(
                    request_id,
                    "eject_confirmation_aborted",
                    serde_json::json!({
                        "attemptNumber": attempt_number,
                        "reason": "target_revalidation_failed"
                    }),
                );
                EjectAttemptError::Failed(format!(
                    "Eject was aborted because the prepared eject target could not be revalidated: {message}"
                ))
            } else {
                EjectAttemptError::Failed(message)
            }
        })?;
        let target_identity = EjectTargetIdentity {
            volume_guid: target.volume_id.clone(),
            mount_path: target.mount_path.clone(),
            physical_disk_number: target.disk_number,
            target_device_instance_id: target.device_id.clone(),
        };
        if let Some(expected) = expected_target {
            if !expected.matches(&target_identity) {
                super::eject_diagnostic(
                    request_id,
                    "eject_confirmation_aborted",
                    serde_json::json!({
                        "attemptNumber": attempt_number,
                        "reason": "resolved_volume_disk_or_pnp_target_changed",
                        "preparedTarget": {
                            "volumeGuid": expected.volume_guid,
                            "mountPath": expected.mount_path,
                            "physicalDiskNumber": expected.physical_disk_number,
                            "targetDeviceInstanceId": expected.target_device_instance_id
                        },
                        "currentTarget": {
                            "volumeGuid": target_identity.volume_guid,
                            "mountPath": target_identity.mount_path,
                            "physicalDiskNumber": target_identity.physical_disk_number,
                            "targetDeviceInstanceId": target_identity.target_device_instance_id
                        }
                    }),
                );
                return Err(EjectAttemptError::Failed(
                    "The volume, physical disk, or PnP removal target changed after preparation. Eject was aborted.".into(),
                ));
            }
            super::eject_diagnostic(
                request_id,
                "prepared_pnp_target_revalidated",
                serde_json::json!({
                    "attemptNumber": attempt_number,
                    "volumeGuid": target_identity.volume_guid,
                    "physicalDiskNumber": target_identity.physical_disk_number,
                    "targetDeviceInstanceId": target_identity.target_device_instance_id,
                    "matchesPreparation": true
                }),
            );
        }
        super::eject_diagnostic(
            request_id,
            "eject_target_resolved",
            serde_json::json!({
                "attemptNumber": attempt_number,
                "volumeGuid": target.volume_id,
                "mountPath": target.mount_path,
                "physicalDiskNumber": target.disk_number,
                "physicalDiskPath": target.physical_disk_path,
                "removableMedia": target.removable_media,
                "targetDeviceInstanceId": target.device_id
            }),
        );
        super::eject_diagnostic(
            request_id,
            "windows_mapping_handles_released",
            serde_json::json!({
                "attemptNumber": attempt_number,
                "volumeGuid": volume_id,
                "mountPath": mount_path,
                "releasedBeforeEjectApi": true
            }),
        );
        log_device_state(
            request_id,
            attempt_number,
            "device_state_before_eject_api",
            target.devinst,
        );

        let mut veto_type = 0i32;
        let mut veto_name = [0u16; 256];
        super::eject_diagnostic(
            request_id,
            "windows_eject_api_invoked",
            serde_json::json!({
                "attemptNumber": attempt_number,
                "api": "CM_Request_Device_EjectW",
                "volumeGuid": volume_id,
                "mountPath": mount_path,
                "physicalDiskNumber": target.disk_number,
                "targetDeviceInstanceId": target.device_id
            }),
        );
        let rc = unsafe {
            CM_Request_Device_EjectW(
                target.devinst,
                &mut veto_type,
                veto_name.as_mut_ptr(),
                veto_name.len() as u32,
                0,
            )
        };
        log_device_state(
            request_id,
            attempt_number,
            "device_state_after_eject_api",
            target.devinst,
        );
        if rc == CR_SUCCESS {
            super::eject_diagnostic(
                request_id,
                "windows_eject_api_result",
                serde_json::json!({
                    "attemptNumber": attempt_number,
                    "configManagerResult": rc,
                    "vetoType": veto_type,
                    "vetoDetail": "",
                    "result": "success",
                    "volumeGuid": volume_id,
                    "physicalDiskNumber": target.disk_number,
                    "targetDeviceInstanceId": target.device_id
                }),
            );
            return Ok(target_identity);
        }
        let veto_text = String::from_utf16_lossy(&veto_name)
            .trim_end_matches('\0')
            .to_string();
        super::eject_diagnostic(
            request_id,
            "windows_eject_api_result",
            serde_json::json!({
                "attemptNumber": attempt_number,
                "configManagerResult": rc,
                "vetoType": veto_type,
                "vetoReason": veto_reason(veto_type),
                "vetoDetail": veto_text,
                "result": if rc == CR_REMOVE_VETOED_CODE { "veto" } else { "failure" },
                "automaticRetry": rc == CR_REMOVE_VETOED_CODE
                    && attempt_number < MAX_EJECT_REQUESTS_PER_CONFIRMATION,
                "explicitUserRetryRequired": rc == CR_REMOVE_VETOED_CODE
                    && attempt_number >= MAX_EJECT_REQUESTS_PER_CONFIRMATION,
                "volumeGuid": volume_id,
                "physicalDiskNumber": target.disk_number,
                "targetDeviceInstanceId": target.device_id
            }),
        );
        let error = EjectAttemptError::Windows {
            config_manager_result: rc,
            veto_type,
            veto_detail: veto_text,
            veto_reason: veto_reason(veto_type).into(),
        };
        if rc == CR_REMOVE_VETOED_CODE {
            super::eject_diagnostic(
                request_id,
                "eject_veto_returned",
                serde_json::json!({
                    "attemptNumber": attempt_number,
                    "configManagerResult": rc,
                    "automaticRetryScheduled": attempt_number
                        < MAX_EJECT_REQUESTS_PER_CONFIRMATION,
                    "explicitUserRetryRequired": attempt_number
                        >= MAX_EJECT_REQUESTS_PER_CONFIRMATION
                }),
            );
        } else {
            super::eject_diagnostic(
                request_id,
                "eject_request_failed",
                serde_json::json!({
                    "attemptNumber": attempt_number,
                    "configManagerResult": rc,
                    "automaticRetry": false
                }),
            );
        }
        Err(error)
    }

    #[cfg(test)]
    mod tests {
        use super::{PnpNode, select_eject_target, veto_reason};
        use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
            PNP_VetoDevice, PNP_VetoOutstandingOpen, PNP_VetoPendingClose,
        };

        #[test]
        fn explains_windows_veto_categories() {
            assert_eq!(
                veto_reason(PNP_VetoOutstandingOpen),
                "open handles are preventing removal"
            );
            assert_eq!(
                veto_reason(PNP_VetoPendingClose),
                "a device close operation is still pending"
            );
            assert_eq!(veto_reason(PNP_VetoDevice), "the device rejected removal");
        }

        fn node(id: &str, removal_policy: Option<u32>) -> PnpNode {
            PnpNode {
                devinst: 1,
                id: id.into(),
                capabilities: None,
                removal_policy,
            }
        }

        #[test]
        fn selects_the_enclosure_not_the_disk_or_shared_root_hub() {
            let chain = [
                node(r"SCSI\DISK&VEN_TOSHIBA&PROD_MQ04ABF100", Some(3)),
                node(r"USB\VID_0BDA&PID_9201", Some(3)),
                node(r"USB\ROOT_HUB30\4&3AF0ECE5&0&0", Some(1)),
            ];
            let target = select_eject_target(&chain).expect("USB enclosure is ejectable");
            assert_eq!(target.id, r"USB\VID_0BDA&PID_9201");
        }

        #[test]
        fn does_not_select_a_non_ejectable_disk_or_root_hub() {
            let chain = [
                node(r"SCSI\DISK&VEN_TOSHIBA&PROD_MQ04ABF100", Some(1)),
                node(r"USB\ROOT_HUB30\4&3AF0ECE5&0&0", Some(1)),
            ];
            assert!(select_eject_target(&chain).is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CR_REMOVE_VETOED_CODE, EjectAttemptError, EjectPhase, EjectTargetIdentity,
        INDEX_BATCH_SIZE, IndexScanner, PreparedEject, Registration, ScanActiveGuard,
        SnapshotAccess, VaultService, VolumeCandidate, flush_and_release_catalog,
        initialize_private_store, is_excluded_directory_name, mark_unseen_files,
        run_single_eject_confirmation, same_mounted_volume_identity, unique_disk_number,
        validate_volume_mount,
    };
    use rusqlite::Connection;
    use std::{
        cell::{Cell, RefCell},
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicBool, Ordering},
        sync::{Arc, Barrier, mpsc},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    fn prepared_eject() -> PreparedEject {
        let registration = registration();
        let volume = VolumeCandidate {
            volume_id: registration.volume_id.clone(),
            serial: registration.serial,
            device_serial: registration.device_serial.clone(),
            label: registration.label.clone(),
            mount_path: "E:\\".into(),
            total_bytes: 1000,
            free_bytes: 500,
        };
        PreparedEject {
            registration,
            target: EjectTargetIdentity {
                volume_guid: volume.volume_id.clone(),
                mount_path: volume.mount_path.clone(),
                physical_disk_number: 4,
                target_device_instance_id: r"USB\VID_1234&PID_5678".into(),
            },
            volume,
        }
    }

    fn windows_veto_error() -> EjectAttemptError {
        EjectAttemptError::Windows {
            config_manager_result: CR_REMOVE_VETOED_CODE,
            veto_type: 1,
            veto_detail: String::new(),
            veto_reason: "open handles are preventing removal".into(),
        }
    }

    fn windows_failure_error(config_manager_result: u32) -> EjectAttemptError {
        EjectAttemptError::Windows {
            config_manager_result,
            veto_type: 0,
            veto_detail: String::new(),
            veto_reason: "Windows rejected the request".into(),
        }
    }

    #[test]
    fn eject_waits_for_active_work_then_keeps_gate_until_cancelled() {
        let service = VaultService::default();
        let snapshot = match service.snapshot_access().expect("begin snapshot") {
            SnapshotAccess::Catalog(guard) => guard,
            _ => panic!("idle vault must allow catalog snapshots"),
        };
        let operation = service.begin_scan().expect("begin scan alongside snapshot");
        let scan_active = ScanActiveGuard(service.scan_active.clone());
        let eject_service = service.clone();
        let (eject_tx, eject_rx) = mpsc::channel();
        let eject_thread = thread::spawn(move || {
            let _ = eject_tx.send(eject_service.begin_preparation("test-eject", || Ok(())));
        });

        let started_at = Instant::now();
        while !service.cancel_requested.load(Ordering::Acquire)
            && started_at.elapsed() < Duration::from_secs(2)
        {
            thread::yield_now();
        }
        assert!(service.cancel_requested.load(Ordering::Acquire));
        assert!(matches!(
            service.snapshot_access().expect("read cached vault state"),
            SnapshotAccess::Cached(_)
        ));
        assert!(eject_rx.try_recv().is_err());

        drop(snapshot);
        drop(scan_active);
        drop(operation);
        let preparation = eject_rx
            .recv()
            .unwrap_or_else(|_| panic!("eject coordination thread ended unexpectedly"));
        let preparation = match preparation {
            Ok(guard) => guard,
            Err(error) => panic!("eject coordination failed: {error}"),
        };
        preparation
            .commit(prepared_eject())
            .expect("commit prepared state");
        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Prepared
        );
        assert!(service.begin_operation().is_err());
        assert!(matches!(
            service.snapshot_access().unwrap(),
            SnapshotAccess::PhysicalOnly(_, _)
        ));
        service
            .cancel_prepared("test-eject")
            .expect("cancel prepared eject");
        assert!(service.begin_operation().is_ok());
        assert!(eject_thread.join().is_ok());
    }

    #[test]
    fn first_click_prepares_without_calling_the_eject_request() {
        let service = VaultService::default();
        let preparation = service
            .begin_preparation("prepare-only", || Ok(()))
            .expect("begin preparation");
        preparation
            .commit(prepared_eject())
            .expect("preparation completes");

        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Prepared
        );
    }

    #[test]
    fn confirmation_acceptance_calls_request_once() {
        let service = VaultService::default();
        service
            .begin_preparation("accept-once", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let confirmation = service.begin_confirmation("accept-once").unwrap();
        let validation_count = Cell::new(0);
        let request_count = Cell::new(0);
        let result = run_single_eject_confirmation(
            "accept-once",
            || {
                validation_count.set(validation_count.get() + 1);
                Ok(())
            },
            |_, request_attempt_number| {
                assert_eq!(request_attempt_number, 1);
                request_count.set(request_count.get() + 1);
                Ok(())
            },
            |_| panic!("a successful first request must not wait"),
            |request_attempt_number| {
                assert_eq!(request_attempt_number, 1);
                Ok(true)
            },
        );
        confirmation.finish(result).unwrap();

        assert_eq!(validation_count.get(), 1);
        assert_eq!(request_count.get(), 1);
        assert_eq!(service.workflow_snapshot().unwrap().phase, EjectPhase::Idle);
    }

    #[test]
    fn preparation_failure_releases_the_storage_gate() {
        let service = VaultService::default();
        let result =
            service.begin_preparation("prepare-failure", || Err("progress delivery failed".into()));

        assert!(result.is_err());
        assert_eq!(service.workflow_snapshot().unwrap().phase, EjectPhase::Idle);
        assert!(service.begin_operation().is_ok());
    }

    #[test]
    fn cancelling_preparation_never_requests_eject_and_restores_operations() {
        let service = VaultService::default();
        service
            .begin_preparation("cancel-without-eject", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();

        service
            .cancel_prepared("cancel-without-eject")
            .expect("cancel preparation");

        assert_eq!(service.workflow_snapshot().unwrap().phase, EjectPhase::Idle);
        assert!(service.begin_operation().is_ok());
    }

    #[test]
    fn duplicate_prepare_and_confirm_commands_are_rejected() {
        let service = VaultService::default();
        let start = Arc::new(Barrier::new(2));
        let entered = Arc::new(Barrier::new(2));
        let workers = (0..2)
            .map(|index| {
                let service = service.clone();
                let start = start.clone();
                let entered = entered.clone();
                thread::spawn(move || {
                    start.wait();
                    let result =
                        service.begin_preparation(&format!("duplicate-{index}"), || Ok(()));
                    let accepted = result.is_ok();
                    entered.wait();
                    drop(result);
                    accepted
                })
            })
            .collect::<Vec<_>>();
        let accepted = workers
            .into_iter()
            .map(|worker| worker.join().expect("preparation worker"))
            .filter(|accepted| *accepted)
            .count();
        assert_eq!(accepted, 1);
        assert_eq!(service.workflow_snapshot().unwrap().phase, EjectPhase::Idle);

        service
            .begin_preparation("duplicate-confirm", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let start = Arc::new(Barrier::new(3));
        let workers = (0..2)
            .map(|_| {
                let service = service.clone();
                let start = start.clone();
                thread::spawn(move || {
                    start.wait();
                    service.begin_confirmation("duplicate-confirm")
                })
            })
            .collect::<Vec<_>>();
        start.wait();
        let mut accepted = None;
        let mut accepted_count = 0;
        for worker in workers {
            if let Ok(confirmation) = worker.join().expect("confirmation worker") {
                accepted_count += 1;
                accepted = Some(confirmation);
            }
        }
        assert_eq!(accepted_count, 1);
        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Ejecting
        );
        let confirmation = accepted.expect("one confirmation must own the eject lock");
        confirmation
            .finish(Err("cancelled in test".into()))
            .unwrap_err();
        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Prepared
        );
    }

    #[test]
    fn veto_waits_500ms_then_revalidates_and_makes_one_automatic_second_request() {
        let service = VaultService::default();
        service
            .begin_preparation("veto", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let confirmation = service.begin_confirmation("veto").unwrap();
        let validation_count = Cell::new(0);
        let request_count = Cell::new(0);
        let verified_attempt = Cell::new(0);
        let sequence = RefCell::new(Vec::new());
        let result = run_single_eject_confirmation(
            "veto",
            || {
                validation_count.set(validation_count.get() + 1);
                sequence.borrow_mut().push("validate");
                Ok(())
            },
            |_, request_attempt_number| {
                assert_eq!(
                    service.workflow_snapshot().unwrap().phase,
                    EjectPhase::Ejecting
                );
                request_count.set(request_count.get() + 1);
                sequence.borrow_mut().push(if request_attempt_number == 1 {
                    "request-1"
                } else {
                    "request-2"
                });
                if request_attempt_number == 1 {
                    Err(windows_veto_error())
                } else {
                    Ok(())
                }
            },
            |delay| {
                assert_eq!(delay, Duration::from_millis(500));
                assert_eq!(
                    service.workflow_snapshot().unwrap().phase,
                    EjectPhase::Ejecting
                );
                assert!(service.begin_operation().is_err());
                sequence.borrow_mut().push("wait-500ms");
                Ok(())
            },
            |request_attempt_number| {
                verified_attempt.set(request_attempt_number);
                sequence.borrow_mut().push("verify-2");
                Ok(true)
            },
        );
        confirmation.finish(result).unwrap();

        assert_eq!(validation_count.get(), 2);
        assert_eq!(request_count.get(), 2);
        assert_eq!(verified_attempt.get(), 2);
        assert_eq!(
            *sequence.borrow(),
            [
                "validate",
                "request-1",
                "wait-500ms",
                "validate",
                "request-2",
                "verify-2"
            ]
        );
        assert_eq!(service.workflow_snapshot().unwrap().phase, EjectPhase::Idle);
    }

    #[test]
    fn second_request_cannot_start_until_injected_retry_delay_completes() {
        let service = VaultService::default();
        service
            .begin_preparation("wait-lock", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let confirmation = service.begin_confirmation("wait-lock").unwrap();
        let wait_service = service.clone();
        let request_service = service.clone();
        let wait_completed = Arc::new(AtomicBool::new(false));
        let request_wait_completed = wait_completed.clone();
        let validation_wait_completed = wait_completed.clone();
        let delay_wait_completed = wait_completed.clone();
        let (wait_started_tx, wait_started_rx) = mpsc::channel();
        let (continue_wait_tx, continue_wait_rx) = mpsc::channel();
        let (second_request_tx, second_request_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let validation_count = Cell::new(0);
            let result = run_single_eject_confirmation(
                "wait-lock",
                || {
                    validation_count.set(validation_count.get() + 1);
                    if validation_count.get() == 2 {
                        assert!(validation_wait_completed.load(Ordering::Acquire));
                    }
                    Ok(())
                },
                move |_, request_attempt_number| {
                    assert_eq!(
                        request_service.workflow_snapshot().unwrap().phase,
                        EjectPhase::Ejecting
                    );
                    if request_attempt_number == 1 {
                        Err(windows_veto_error())
                    } else {
                        assert!(request_wait_completed.load(Ordering::Acquire));
                        second_request_tx.send(()).expect("signal second request");
                        Ok(())
                    }
                },
                move |delay| {
                    assert_eq!(delay, Duration::from_millis(500));
                    assert_eq!(
                        wait_service.workflow_snapshot().unwrap().phase,
                        EjectPhase::Ejecting
                    );
                    assert!(wait_service.begin_operation().is_err());
                    wait_started_tx.send(delay).expect("signal retry wait");
                    continue_wait_rx.recv().expect("release retry wait");
                    delay_wait_completed.store(true, Ordering::Release);
                    Ok(())
                },
                |_| Ok(true),
            );
            (result, validation_count.get())
        });

        assert_eq!(
            wait_started_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("retry wait should start"),
            Duration::from_millis(500)
        );
        assert!(second_request_rx.try_recv().is_err());
        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Ejecting
        );
        assert!(service.begin_operation().is_err());

        continue_wait_tx.send(()).expect("complete retry wait");
        let (result, validation_count) = worker.join().expect("confirmation worker");
        assert!(
            result.is_ok(),
            "second request should succeed after the wait"
        );
        second_request_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second request should start after the wait");
        assert_eq!(validation_count, 2);
        confirmation.finish(result).unwrap();
        assert_eq!(service.workflow_snapshot().unwrap().phase, EjectPhase::Idle);
    }

    #[test]
    fn two_vetoes_return_final_error_and_keep_vault_prepared() {
        let service = VaultService::default();
        service
            .begin_preparation("two-vetoes", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let confirmation = service.begin_confirmation("two-vetoes").unwrap();
        let validation_count = Cell::new(0);
        let request_count = Cell::new(0);
        let wait_count = Cell::new(0);
        let verify_count = Cell::new(0);
        let result = run_single_eject_confirmation(
            "two-vetoes",
            || {
                validation_count.set(validation_count.get() + 1);
                Ok(())
            },
            |_, _| {
                request_count.set(request_count.get() + 1);
                Err(windows_veto_error())
            },
            |delay| {
                assert_eq!(delay, Duration::from_millis(500));
                wait_count.set(wait_count.get() + 1);
                Ok(())
            },
            |_| {
                verify_count.set(verify_count.get() + 1);
                Ok(false)
            },
        );
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .contains("Configuration Manager error 23")
        );
        confirmation.finish(result).unwrap_err();

        assert_eq!(validation_count.get(), 2);
        assert_eq!(request_count.get(), 2);
        assert_eq!(wait_count.get(), 1);
        assert_eq!(verify_count.get(), 0);
        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Prepared
        );
        assert!(service.begin_operation().is_err());
    }

    #[test]
    fn non_veto_windows_error_does_not_retry() {
        let service = VaultService::default();
        service
            .begin_preparation("non-veto", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let confirmation = service.begin_confirmation("non-veto").unwrap();
        let validation_count = Cell::new(0);
        let request_count = Cell::new(0);
        let result = run_single_eject_confirmation(
            "non-veto",
            || {
                validation_count.set(validation_count.get() + 1);
                Ok(())
            },
            |_, _| {
                request_count.set(request_count.get() + 1);
                Err(windows_failure_error(5))
            },
            |_| panic!("a non-veto error must not wait"),
            |_| panic!("a failed API request must not verify removal"),
        );
        assert!(result.as_ref().unwrap_err().contains("error 5"));
        confirmation.finish(result).unwrap_err();

        assert_eq!(validation_count.get(), 1);
        assert_eq!(request_count.get(), 1);
        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Prepared
        );
    }

    #[test]
    fn identity_mismatch_before_retry_blocks_second_request() {
        let service = VaultService::default();
        service
            .begin_preparation("identity-mismatch", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let confirmation = service.begin_confirmation("identity-mismatch").unwrap();
        let validation_count = Cell::new(0);
        let request_count = Cell::new(0);
        let wait_count = Cell::new(0);
        let result = run_single_eject_confirmation(
            "identity-mismatch",
            || {
                validation_count.set(validation_count.get() + 1);
                if validation_count.get() == 1 {
                    Ok(())
                } else {
                    Err("The physical disk mapping changed.".into())
                }
            },
            |_, _| {
                request_count.set(request_count.get() + 1);
                Err(windows_veto_error())
            },
            |delay| {
                assert_eq!(delay, Duration::from_millis(500));
                assert_eq!(
                    service.workflow_snapshot().unwrap().phase,
                    EjectPhase::Ejecting
                );
                wait_count.set(wait_count.get() + 1);
                Ok(())
            },
            |_| panic!("identity mismatch must stop before removal verification"),
        );
        assert_eq!(
            result.as_ref().unwrap_err(),
            "The physical disk mapping changed."
        );
        confirmation.finish(result).unwrap_err();

        assert_eq!(validation_count.get(), 2);
        assert_eq!(request_count.get(), 1);
        assert_eq!(wait_count.get(), 1);
        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Prepared
        );
    }

    #[test]
    fn explicit_try_again_starts_a_new_bounded_two_request_sequence() {
        let service = VaultService::default();
        service
            .begin_preparation("try-again", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let request_count = Cell::new(0);
        let validation_count = Cell::new(0);
        let wait_count = Cell::new(0);

        let first = service.begin_confirmation("try-again").unwrap();
        let first_result = run_single_eject_confirmation(
            "try-again",
            || {
                validation_count.set(validation_count.get() + 1);
                Ok(())
            },
            |_, _| {
                request_count.set(request_count.get() + 1);
                Err(windows_veto_error())
            },
            |delay| {
                assert_eq!(delay, Duration::from_millis(500));
                wait_count.set(wait_count.get() + 1);
                Ok(())
            },
            |_| panic!("two vetoes must not verify removal"),
        );
        first.finish(first_result).unwrap_err();

        let second = service.begin_confirmation("try-again").unwrap();
        assert_eq!(second.attempt_number, 2);
        let second_result = run_single_eject_confirmation(
            "try-again",
            || {
                validation_count.set(validation_count.get() + 1);
                Ok(())
            },
            |_, request_attempt_number| {
                request_count.set(request_count.get() + 1);
                if request_attempt_number == 1 {
                    Err(windows_veto_error())
                } else {
                    Ok(())
                }
            },
            |delay| {
                assert_eq!(delay, Duration::from_millis(500));
                wait_count.set(wait_count.get() + 1);
                Ok(())
            },
            |_| Ok(true),
        );
        second.finish(second_result).unwrap();

        assert_eq!(request_count.get(), 4);
        assert_eq!(validation_count.get(), 4);
        assert_eq!(wait_count.get(), 2);
        assert_eq!(service.workflow_snapshot().unwrap().phase, EjectPhase::Idle);
    }

    #[test]
    fn successful_eject_requires_verified_unmount_before_unlocking() {
        let service = VaultService::default();
        service
            .begin_preparation("verify-removal", || Ok(()))
            .unwrap()
            .commit(prepared_eject())
            .unwrap();
        let confirmation = service.begin_confirmation("verify-removal").unwrap();
        let result = run_single_eject_confirmation(
            "verify-removal",
            || Ok(()),
            |_, _| Ok(()),
            |_| panic!("a successful API request must not wait"),
            |_| Ok(false),
        );
        confirmation.finish(result).unwrap_err();

        assert_eq!(
            service.workflow_snapshot().unwrap().phase,
            EjectPhase::Prepared
        );
    }

    #[test]
    fn prepared_target_comparison_rejects_changed_disk_or_pnp_node() {
        let original = EjectTargetIdentity {
            volume_guid: r"\\?\Volume{test}".into(),
            mount_path: "E:\\".into(),
            physical_disk_number: 4,
            target_device_instance_id: r"USB\VID_1234&PID_5678".into(),
        };
        let same_target = EjectTargetIdentity {
            volume_guid: r"\\?\volume{TEST}".into(),
            mount_path: "e:\\".into(),
            physical_disk_number: 4,
            target_device_instance_id: r"usb\vid_1234&pid_5678".into(),
        };
        let changed_target = EjectTargetIdentity {
            physical_disk_number: 5,
            ..same_target.clone()
        };
        assert!(original.matches(&same_target));
        assert!(!original.matches(&changed_target));
    }

    #[test]
    fn prepared_volume_comparison_rejects_changed_device_identity_or_mount() {
        let first = VolumeCandidate {
            volume_id: r"\\?\Volume{test}".into(),
            serial: 123,
            device_serial: Some("device-a".into()),
            label: "Vault".into(),
            mount_path: "E:\\".into(),
            total_bytes: 1000,
            free_bytes: 500,
        };
        let same_identity = VolumeCandidate {
            volume_id: r"\\?\volume{TEST}".into(),
            mount_path: "e:\\".into(),
            ..first.clone()
        };
        let changed_device = VolumeCandidate {
            device_serial: Some("device-b".into()),
            ..same_identity.clone()
        };
        let changed_mount = VolumeCandidate {
            mount_path: "F:\\".into(),
            ..same_identity.clone()
        };
        assert!(same_mounted_volume_identity(&first, &same_identity));
        assert!(!same_mounted_volume_identity(&first, &changed_device));
        assert!(!same_mounted_volume_identity(&first, &changed_mount));
    }

    #[test]
    fn preparation_checkpoints_and_closes_catalog_before_confirmation() {
        let volume_root = TestVolume::new();
        let registration = registration();
        initialize_private_store(&volume_root.0, &registration).expect("initialize test catalog");
        let volume = VolumeCandidate {
            volume_id: registration.volume_id,
            serial: registration.serial,
            device_serial: registration.device_serial,
            label: registration.label,
            mount_path: volume_root.0.to_string_lossy().into_owned(),
            total_bytes: 1000,
            free_bytes: 500,
        };

        flush_and_release_catalog(&volume, "catalog-release-test")
            .expect("flush and release catalog connection");
        let catalog = private(&volume_root.0)
            .join("index")
            .join("catalog.sqlite3");
        let moved_catalog = catalog.with_file_name("catalog.released.sqlite3");
        fs::rename(&catalog, &moved_catalog).expect("catalog handle was released");
    }

    struct TestVolume(PathBuf);

    impl TestVolume {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "filemind-vault-init-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("create test volume");
            Self(path)
        }
    }

    impl Drop for TestVolume {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn registration() -> Registration {
        Registration {
            volume_id: r"\?olume{test-volume}".into(),
            serial: 1234,
            device_serial: Some("device-test".into()),
            label: "Test Vault".into(),
        }
    }

    #[test]
    fn extent_mapping_accepts_one_disk_and_rejects_empty_or_spanned_volumes() {
        assert_eq!(unique_disk_number(&[1, 1]).unwrap(), 1);
        assert_eq!(
            unique_disk_number(&[]),
            Err("the volume has no physical disk extents")
        );
        assert_eq!(
            unique_disk_number(&[1, 2]),
            Err("the volume spans multiple physical disks")
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "read-only hardware mapping diagnostic; requires FILEMIND_EJECT_VOLUME_ID and FILEMIND_EJECT_MOUNT_PATH"]
    fn maps_selected_volume_without_requesting_ejection() {
        let volume_id = std::env::var("FILEMIND_EJECT_VOLUME_ID")
            .expect("set FILEMIND_EJECT_VOLUME_ID to the registered volume GUID");
        let mount_path = std::env::var("FILEMIND_EJECT_MOUNT_PATH")
            .expect("set FILEMIND_EJECT_MOUNT_PATH to its current mount root");
        let target = super::windows_safe_eject::resolve_target(&volume_id, &mount_path)
            .expect("selected mounted volume should map to one PnP eject target");
        println!("Read-only eject mapping: {target:#?}");
    }

    fn private(root: &Path) -> PathBuf {
        root.join(".filemind")
    }

    fn test_catalog() -> Connection {
        let db = Connection::open_in_memory().expect("open test catalog");
        db.execute_batch(
            "CREATE TABLE files(file_id INTEGER PRIMARY KEY, relative_path TEXT NOT NULL UNIQUE, name TEXT NOT NULL, extension TEXT NOT NULL, size INTEGER NOT NULL, modified_unix INTEGER, indexed_at INTEGER NOT NULL, present INTEGER NOT NULL DEFAULT 1, last_seen_run INTEGER);
             CREATE TABLE index_runs(run_id INTEGER PRIMARY KEY, started_at INTEGER NOT NULL, completed_at INTEGER, status TEXT NOT NULL, files_seen INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE scan_issues(issue_id INTEGER PRIMARY KEY, run_id INTEGER NOT NULL, relative_path TEXT NOT NULL, kind TEXT NOT NULL, reason TEXT NOT NULL, recorded_at INTEGER NOT NULL);",
        )
        .expect("create test schema");
        db
    }

    fn start_test_run(db: &Connection) -> i64 {
        db.execute(
            "INSERT INTO index_runs(started_at,status) VALUES(0,'running')",
            [],
        )
        .expect("create test scan run");
        db.last_insert_rowid()
    }

    fn write_test_marker(root: &Path, registration: &Registration) {
        let private = private(root);
        fs::create_dir_all(&private).expect("create private directory");
        fs::write(
            private.join("manifest.json"),
            serde_json::to_vec(registration).expect("serialize registration"),
        )
        .expect("write identity marker");
    }

    fn assert_required_directories(root: &Path) {
        for components in [
            &["config"][..],
            &["index"][..],
            &["index", "extracted-text"][..],
            &["index", "ocr"][..],
            &["cache"][..],
            &["cache", "thumbnails"][..],
            &["cache", "previews"][..],
            &["cache", "temp"][..],
            &["history"][..],
            &["recovery"][..],
        ] {
            let path = components
                .iter()
                .fold(private(root), |path, component| path.join(component));
            assert!(path.is_dir(), "expected directory {}", path.display());
        }
    }

    #[test]
    fn creates_all_nested_directories_on_a_fresh_volume() {
        let volume = TestVolume::new();
        initialize_private_store(&volume.0, &registration()).expect("initialize fresh volume");

        assert_required_directories(&volume.0);
        assert!(private(&volume.0).join("manifest.json").is_file());
        assert!(
            private(&volume.0)
                .join("index")
                .join("catalog.sqlite3")
                .is_file()
        );
    }

    #[test]
    fn reuses_existing_parent_directories() {
        let volume = TestVolume::new();
        let private = private(&volume.0);
        fs::create_dir(&private).expect("create private directory");
        fs::write(
            private.join("manifest.json"),
            serde_json::to_vec(&registration()).expect("serialize registration"),
        )
        .expect("write existing identity marker");
        fs::create_dir_all(private.join("index").join("extracted-text"))
            .expect("create preexisting index parents");
        fs::create_dir(private.join("cache")).expect("create preexisting cache parent");

        initialize_private_store(&volume.0, &registration()).expect("resume initialization");
        assert_required_directories(&volume.0);
    }

    #[test]
    fn retries_after_partial_failure_without_replacing_existing_data() {
        let volume = TestVolume::new();
        let private = private(&volume.0);
        fs::create_dir(&private).expect("create private directory");
        fs::write(
            private.join("manifest.json"),
            serde_json::to_vec(&registration()).expect("serialize registration"),
        )
        .expect("write existing identity marker");
        fs::create_dir(private.join("config")).expect("create partial config directory");
        let preserved_config = private.join("config").join("user-settings.json");
        fs::write(&preserved_config, b"keep this config").expect("write existing config");
        fs::create_dir(private.join("index")).expect("create partial index directory");
        let catalog = private.join("index").join("catalog.sqlite3");
        let conn = Connection::open(&catalog).expect("create existing catalog");
        conn.execute_batch(
            "CREATE TABLE preserved_data(value TEXT NOT NULL);
             INSERT INTO preserved_data(value) VALUES('keep this row');",
        )
        .expect("seed existing catalog data");
        drop(conn);
        fs::create_dir(private.join("cache")).expect("create partial cache directory");
        let blocker = private.join("cache").join("thumbnails");
        fs::write(&blocker, b"leave unrelated file alone").expect("create blocking file");

        let error = initialize_private_store(&volume.0, &registration())
            .expect_err("file blocker should prevent directory creation");
        assert!(error.contains(&blocker.display().to_string()), "{error}");
        assert_eq!(
            fs::read(&blocker).expect("read blocking file"),
            b"leave unrelated file alone"
        );
        assert_eq!(
            fs::read(&preserved_config).expect("read config"),
            b"keep this config"
        );

        fs::remove_file(&blocker).expect("remove test-only blocker");
        initialize_private_store(&volume.0, &registration()).expect("retry initialization");
        assert_required_directories(&volume.0);
        assert_eq!(
            fs::read(&preserved_config).expect("read preserved config"),
            b"keep this config"
        );
        let conn = Connection::open(&catalog).expect("reopen catalog");
        let value: String = conn
            .query_row("SELECT value FROM preserved_data", [], |row| row.get(0))
            .expect("existing data must remain");
        assert_eq!(value, "keep this row");
    }

    #[test]
    fn rejects_missing_and_non_directory_mount_paths() {
        let volume = TestVolume::new();
        let missing = volume.0.join("missing-volume");
        assert!(validate_volume_mount(&missing).is_err());

        let file = volume.0.join("not-a-volume");
        fs::write(&file, b"not a directory").expect("create invalid mount target");
        let error = validate_volume_mount(&file).expect_err("file is not a valid mount root");
        assert!(error.contains(&file.display().to_string()), "{error}");
    }

    #[test]
    fn excludes_protected_directories_and_continues_after_a_disappearing_directory() {
        let volume = TestVolume::new();
        let registration = registration();
        write_test_marker(&volume.0, &registration);
        fs::create_dir_all(volume.0.join("$RECYCLE.BIN").join("nested"))
            .expect("create recycle directory");
        fs::create_dir_all(volume.0.join("System Volume Information").join("nested"))
            .expect("create system information directory");
        fs::create_dir_all(volume.0.join("ordinary").join("nested"))
            .expect("create accessible nested directory");
        fs::write(
            volume
                .0
                .join("$RECYCLE.BIN")
                .join("nested")
                .join("deleted.txt"),
            b"protected",
        )
        .expect("write protected fixture");
        fs::write(
            volume
                .0
                .join("System Volume Information")
                .join("nested")
                .join("private.txt"),
            b"protected",
        )
        .expect("write protected fixture");
        fs::write(
            volume.0.join("ordinary").join("nested").join("keep.txt"),
            b"index this",
        )
        .expect("write accessible fixture");

        let mut db = test_catalog();
        let run_id = start_test_run(&db);
        let cancel_requested = AtomicBool::new(false);
        let mut scanner =
            IndexScanner::new(&volume.0, &registration, &mut db, run_id, &cancel_requested);
        let missing = volume.0.join("disappeared");
        scanner
            .scan_directory(&missing)
            .expect("missing nested directory is recoverable");
        scanner
            .record_failure(
                &volume.0.join("access-denied"),
                "directory",
                &std::io::Error::from_raw_os_error(5),
            )
            .expect("access-denied directory is recoverable");
        scanner
            .scan_directory(&volume.0)
            .expect("continue scanning accessible siblings");
        scanner.flush().expect("commit test index batch");
        let summary = scanner.summary();
        assert_eq!(summary.files_discovered, 1);
        assert_eq!(summary.indexed_files, 1);
        assert_eq!(summary.skipped_directories, 2);
        assert_eq!(summary.status, "partial");
        assert_eq!(summary.issues[0].relative_path, "disappeared");
        drop(scanner);

        let paths = db
            .prepare("SELECT relative_path FROM files ORDER BY relative_path")
            .expect("prepare file query")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query indexed files")
            .collect::<Result<Vec<_>, _>>()
            .expect("read indexed paths");
        assert_eq!(paths, vec!["ordinary/nested/keep.txt"]);
        let excluded_count: i64 = db
            .query_row(
                "SELECT count(*) FROM scan_issues WHERE kind='excluded_directory'",
                [],
                |row| row.get(0),
            )
            .expect("count excluded directories");
        assert_eq!(excluded_count, 3);
    }

    #[test]
    fn disappearing_file_is_recorded_without_blocking_other_files() {
        let volume = TestVolume::new();
        let registration = registration();
        write_test_marker(&volume.0, &registration);
        let missing_file = volume.0.join("disappeared.txt");
        fs::write(&missing_file, b"remove before inspection").expect("create disappearing file");
        fs::remove_file(&missing_file).expect("simulate a file disappearing");
        fs::write(volume.0.join("available.txt"), b"keep indexing")
            .expect("create accessible file");

        let mut db = test_catalog();
        let run_id = start_test_run(&db);
        let cancel_requested = AtomicBool::new(false);
        let mut scanner =
            IndexScanner::new(&volume.0, &registration, &mut db, run_id, &cancel_requested);
        scanner
            .index_file(&missing_file)
            .expect("disappearing file is recoverable");
        scanner
            .scan_directory(&volume.0)
            .expect("accessible files still index");
        scanner.flush().expect("commit indexing batch");
        let summary = scanner.summary();
        assert_eq!(summary.files_discovered, 2);
        assert_eq!(summary.indexed_files, 1);
        assert_eq!(summary.files_skipped, 1);
        assert_eq!(summary.failed_files, 1);
        drop(scanner);

        let count: i64 = db
            .query_row("SELECT count(*) FROM files", [], |row| row.get(0))
            .expect("query indexed files");
        assert_eq!(count, 1);
        let reason: String = db
            .query_row(
                "SELECT reason FROM scan_issues WHERE relative_path='disappeared.txt'",
                [],
                |row| row.get(0),
            )
            .expect("read disappearance issue");
        assert!(!reason.is_empty());
    }

    #[test]
    fn committed_records_survive_a_later_directory_failure() {
        let volume = TestVolume::new();
        let registration = registration();
        write_test_marker(&volume.0, &registration);
        let accessible = volume.0.join("accessible");
        fs::create_dir(&accessible).expect("create accessible directory");
        fs::write(accessible.join("committed.txt"), b"indexed before error")
            .expect("create accessible file");

        let mut db = test_catalog();
        let run_id = start_test_run(&db);
        let cancel_requested = AtomicBool::new(false);
        let mut scanner =
            IndexScanner::new(&volume.0, &registration, &mut db, run_id, &cancel_requested);
        scanner
            .scan_directory(&accessible)
            .expect("index accessible directory");
        scanner
            .flush()
            .expect("commit accessible batch before failure");
        scanner
            .scan_directory(&volume.0.join("disappeared-directory"))
            .expect("later directory failure is recoverable");
        assert_eq!(scanner.summary().status, "partial");
        drop(scanner);

        let path: String = db
            .query_row("SELECT relative_path FROM files", [], |row| row.get(0))
            .expect("previously committed file remains");
        assert_eq!(path, "accessible/committed.txt");
    }

    #[test]
    fn inaccessible_directory_preserves_its_old_records_during_reconciliation() {
        let volume = TestVolume::new();
        let registration = registration();
        write_test_marker(&volume.0, &registration);
        let mut db = test_catalog();
        db.execute(
            "INSERT INTO files(relative_path,name,extension,size,indexed_at,present,last_seen_run) VALUES('missing/old.txt','old.txt','txt',3,0,1,0)",
            [],
        )
        .expect("seed existing record under inaccessible directory");
        db.execute(
            "INSERT INTO files(relative_path,name,extension,size,indexed_at,present,last_seen_run) VALUES('gone.txt','gone.txt','txt',3,0,1,0)",
            [],
        )
        .expect("seed stale record outside skipped directory");
        let run_id = start_test_run(&db);
        let cancel_requested = AtomicBool::new(false);
        let mut scanner =
            IndexScanner::new(&volume.0, &registration, &mut db, run_id, &cancel_requested);
        scanner
            .scan_directory(&volume.0.join("missing"))
            .expect("missing directory is recorded");
        scanner.flush().expect("commit directory issue");
        drop(scanner);
        let cancel_requested = AtomicBool::new(false);
        assert!(
            !mark_unseen_files(&mut db, run_id, &cancel_requested)
                .expect("reconcile stale records")
        );

        let preserved: i64 = db
            .query_row(
                "SELECT present FROM files WHERE relative_path='missing/old.txt'",
                [],
                |row| row.get(0),
            )
            .expect("read preserved old record");
        let stale: i64 = db
            .query_row(
                "SELECT present FROM files WHERE relative_path='gone.txt'",
                [],
                |row| row.get(0),
            )
            .expect("read stale old record");
        assert_eq!(preserved, 1);
        assert_eq!(stale, 0);
    }

    #[test]
    fn repeated_indexing_updates_existing_rows_without_duplicates() {
        let volume = TestVolume::new();
        let registration = registration();
        write_test_marker(&volume.0, &registration);
        let file = volume.0.join("repeat.txt");
        fs::write(&file, b"first").expect("create indexed file");
        let mut db = test_catalog();
        let cancel_requested = AtomicBool::new(false);

        for update_file in [false, true] {
            if update_file {
                fs::write(&file, b"updated size").expect("modify indexed file");
            }
            let run_id = start_test_run(&db);
            let mut scanner =
                IndexScanner::new(&volume.0, &registration, &mut db, run_id, &cancel_requested);
            scanner
                .scan_directory(&volume.0)
                .expect("scan existing file");
            scanner.flush().expect("commit scan");
        }

        let (count, size): (i64, i64) = db
            .query_row(
                "SELECT count(*),max(size) FROM files WHERE relative_path='repeat.txt'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read updated indexed row");
        assert_eq!(count, 1);
        assert_eq!(size, 12);
    }

    #[test]
    fn cancellation_keeps_committed_batches_and_catalog_usable() {
        let volume = TestVolume::new();
        let registration = registration();
        write_test_marker(&volume.0, &registration);
        fs::write(volume.0.join("already-committed.txt"), b"keep")
            .expect("create file for first batch");
        let mut db = test_catalog();
        let cancel_requested = AtomicBool::new(false);
        let first_run = start_test_run(&db);
        let mut first = IndexScanner::new(
            &volume.0,
            &registration,
            &mut db,
            first_run,
            &cancel_requested,
        );
        first.scan_directory(&volume.0).expect("scan first batch");
        first.flush().expect("commit first batch");
        drop(first);

        cancel_requested.store(true, Ordering::Release);
        let second_run = start_test_run(&db);
        let mut cancelled = IndexScanner::new(
            &volume.0,
            &registration,
            &mut db,
            second_run,
            &cancel_requested,
        );
        cancelled
            .scan_directory(&volume.0)
            .expect("cancellation is not a database failure");
        cancelled.flush().expect("flush cancellation batch");
        assert_eq!(cancelled.summary().status, "cancelled");
        drop(cancelled);

        let integrity: String = db
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .expect("check catalog after cancellation");
        let count: i64 = db
            .query_row("SELECT count(*) FROM files", [], |row| row.get(0))
            .expect("read committed row after cancellation");
        assert_eq!(integrity, "ok");
        assert_eq!(count, 1);
    }

    #[test]
    fn indexing_commits_bounded_batches_before_finishing() {
        let volume = TestVolume::new();
        let registration = registration();
        write_test_marker(&volume.0, &registration);
        let batch_root = volume.0.join("batch");
        fs::create_dir(&batch_root).expect("create batch directory");
        for index in 0..=INDEX_BATCH_SIZE {
            fs::write(batch_root.join(format!("file-{index}.txt")), b"batch")
                .expect("create batch test file");
        }
        let mut db = test_catalog();
        let run_id = start_test_run(&db);
        let cancel_requested = AtomicBool::new(false);
        let mut scanner =
            IndexScanner::new(&volume.0, &registration, &mut db, run_id, &cancel_requested);
        scanner
            .scan_directory(&batch_root)
            .expect("scan batch fixture");
        let committed_during_scan: i64 = scanner
            .db
            .query_row("SELECT count(*) FROM files", [], |row| row.get(0))
            .expect("read rows committed before final flush");
        assert_eq!(committed_during_scan, INDEX_BATCH_SIZE as i64);
        scanner.flush().expect("commit remaining records");
        assert_eq!(
            scanner.summary().indexed_files,
            (INDEX_BATCH_SIZE + 1) as u64
        );
    }

    #[test]
    fn protected_directory_matching_is_case_insensitive_and_exact() {
        for name in [
            "$RECYCLE.BIN",
            "$recycle.bin",
            "System Volume Information",
            ".FILEMIND",
        ] {
            assert!(is_excluded_directory_name(std::ffi::OsStr::new(name)));
        }
        assert!(!is_excluded_directory_name(std::ffi::OsStr::new(
            "not-.filemind"
        )));
        assert!(!is_excluded_directory_name(std::ffi::OsStr::new(
            "$RECYCLE.BIN.old"
        )));
    }

    #[test]
    #[ignore = "opt-in: creates only missing Filemind-owned directories on the selected volume"]
    fn resumes_initialization_on_an_explicitly_selected_mounted_volume() {
        let root = PathBuf::from(
            std::env::var_os("FILEMIND_TEST_VOLUME_ROOT")
                .expect("set FILEMIND_TEST_VOLUME_ROOT to the selected mounted volume"),
        );
        validate_volume_mount(&root).expect("selected mount must be accessible");
        let marker_path = root.join(".filemind").join("manifest.json");
        let registration: Registration = serde_json::from_slice(
            &fs::read(&marker_path).expect("an existing identity marker is required"),
        )
        .expect("existing identity marker must be valid");
        let canonical_root = fs::canonicalize(&root).expect("canonicalize selected volume");
        let matching_candidate = super::discover_volumes()
            .expect("discover mounted volumes")
            .into_iter()
            .find(|candidate| {
                fs::canonicalize(&candidate.mount_path)
                    .map(|candidate_root| candidate_root == canonical_root)
                    .unwrap_or(false)
                    && candidate
                        .volume_id
                        .eq_ignore_ascii_case(&registration.volume_id)
                    && candidate.serial == registration.serial
                    && candidate.device_serial == registration.device_serial
            })
            .expect("mounted volume identity must match the existing marker");
        assert_eq!(matching_candidate.serial, registration.serial);

        initialize_private_store(&root, &registration)
            .expect("resume initialization without resetting the existing identity");
        assert_required_directories(&root);
    }
}
