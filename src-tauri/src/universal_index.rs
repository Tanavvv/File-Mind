use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager, State};

mod usn;

const SCHEMA_VERSION: i64 = 3;
const WRITE_BATCH_SIZE: usize = 500;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const USN_REASON_DATA_OVERWRITE: u32 = 0x1;
const USN_REASON_DATA_EXTEND: u32 = 0x2;
const USN_REASON_DATA_TRUNCATION: u32 = 0x4;
const USN_REASON_FILE_CREATE: u32 = 0x100;
const USN_REASON_FILE_DELETE: u32 = 0x200;
const USN_REASON_RENAME_OLD_NAME: u32 = 0x1000;
const USN_REASON_RENAME_NEW_NAME: u32 = 0x2000;
const USN_REASON_BASIC_INFO_CHANGE: u32 = 0x8000;
const USN_REASON_HARD_LINK_CHANGE: u32 = 0x10000;
const USN_REASON_REPARSE_POINT_CHANGE: u32 = 0x100000;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UniversalVolume {
    id: String,
    volume_guid: String,
    serial_number: Option<u32>,
    label: String,
    file_system: Option<String>,
    volume_type: String,
    root_path: String,
    mount_points: Vec<String>,
    available: bool,
    error: Option<String>,
    sync_status: String,
    last_index_started_unix: Option<i64>,
    last_index_completed_unix: Option<i64>,
    last_sync_unix: Option<i64>,
    last_index_status: Option<String>,
}

fn sqlite_count(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UniversalIndexProgress {
    status: String,
    volume_id: Option<String>,
    current_path: Option<String>,
    entries_indexed: u64,
    directories_visited: u64,
    error: Option<String>,
}

#[derive(Clone, Default)]
pub struct UniversalIndexService {
    active: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    progress: Arc<Mutex<UniversalIndexProgress>>,
}

#[derive(Clone)]
struct DiscoveredVolume {
    id: String,
    volume_guid: String,
    serial_number: Option<u32>,
    label: String,
    file_system: Option<String>,
    volume_type: String,
    root_path: PathBuf,
    mount_points: Vec<String>,
    available: bool,
    error: Option<String>,
}

struct EntryRecord {
    relative_path: String,
    full_path: String,
    name: String,
    extension: Option<String>,
    size: Option<i64>,
    created_unix: Option<i64>,
    modified_unix: Option<i64>,
    accessed_unix: Option<i64>,
    is_directory: bool,
    attributes: u32,
    file_reference: Option<String>,
    parent_reference: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JournalCheckpoint {
    journal_id: u64,
    usn: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunStatus {
    Complete,
    Partial,
    Cancelled,
}

#[tauri::command]
pub fn get_universal_index_volumes(app: AppHandle) -> Result<Vec<UniversalVolume>, String> {
    let volumes = discover_platform_volumes()?;
    let mut db = open_catalog(&app)?;
    refresh_volumes(&mut db, &volumes)?;
    read_volumes(&db)
}

#[tauri::command]
pub fn start_universal_indexing(
    app: AppHandle,
    state: State<'_, UniversalIndexService>,
    volume_id: Option<String>,
) -> Result<(), String> {
    let service = state.inner().clone();
    if service
        .active
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("Universal indexing is already running.".into());
    }

    service.cancel_requested.store(false, Ordering::Release);
    if let Err(error) = set_progress(
        &service,
        UniversalIndexProgress {
            status: "discovering".into(),
            volume_id,
            ..UniversalIndexProgress::default()
        },
    ) {
        service.active.store(false, Ordering::Release);
        return Err(error);
    }

    let worker_service = service.clone();
    let _worker = tauri::async_runtime::spawn_blocking(move || {
        let _active = ActiveGuard(worker_service.active.clone());
        let result = run_indexing(&app, &worker_service);
        match result {
            Ok(status) => {
                if let Ok(mut progress) = worker_service.progress.lock() {
                    progress.status = status;
                }
            }
            Err(error) => {
                if let Ok(mut progress) = worker_service.progress.lock() {
                    progress.status = "failed".into();
                    progress.error = Some(error);
                }
            }
        }
    });

    Ok(())
}

struct ActiveGuard(Arc<AtomicBool>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[tauri::command]
pub fn cancel_universal_indexing(state: State<'_, UniversalIndexService>) -> Result<(), String> {
    if !state.active.load(Ordering::Acquire) {
        return Err("Universal indexing is not running.".into());
    }
    state.cancel_requested.store(true, Ordering::Release);
    Ok(())
}

#[tauri::command]
pub fn get_universal_index_progress(
    state: State<'_, UniversalIndexService>,
) -> Result<UniversalIndexProgress, String> {
    state
        .progress
        .lock()
        .map(|progress| progress.clone())
        .map_err(|_| "Universal index progress is unavailable.".to_string())
}

fn run_indexing(app: &AppHandle, service: &UniversalIndexService) -> Result<String, String> {
    let discovered = discover_platform_volumes()?;
    let mut db = open_catalog(app)?;
    refresh_volumes(&mut db, &discovered)?;

    let selected_id = service
        .progress
        .lock()
        .map_err(|_| "Universal index progress is unavailable.".to_string())?
        .volume_id
        .clone();
    let selected: Vec<_> = discovered
        .into_iter()
        .filter(|volume| {
            selected_id
                .as_deref()
                .map(|id| id == volume.id)
                .unwrap_or(true)
        })
        .collect();
    if selected.is_empty() {
        return Err(match selected_id {
            Some(id) => format!("Volume {id} is not currently available."),
            None => "Windows did not report any indexable volumes.".into(),
        });
    }

    let private_data_dir = app
        .path()
        .app_local_data_dir()
        .map_err(|error| format!("Could not resolve Filemind Local AppData: {error}"))?;
    let mut any_completed = false;
    let mut any_partial = false;
    let mut any_cancelled = false;
    let mut errors = Vec::new();

    for volume in selected {
        if service.cancel_requested.load(Ordering::Acquire) {
            any_cancelled = true;
            break;
        }
        if !volume.available {
            let error = volume
                .error
                .clone()
                .unwrap_or_else(|| "The volume is not accessible.".into());
            set_volume_error(&mut db, &volume.id, &error)?;
            errors.push(format!("{}: {error}", volume.volume_guid));
            continue;
        }

        match synchronize_volume(
            &mut db,
            &volume,
            &private_data_dir,
            &service.cancel_requested,
            |update| set_progress(service, update),
        ) {
            Ok(RunStatus::Complete) => any_completed = true,
            Ok(RunStatus::Partial) => {
                any_partial = true;
                errors.push(format!(
                    "{}: indexing was partial; stale records were retained",
                    volume.volume_guid
                ));
            }
            Ok(RunStatus::Cancelled) => {
                any_cancelled = true;
                break;
            }
            Err(error) => {
                set_volume_error(&mut db, &volume.id, &error)?;
                errors.push(format!("{}: {error}", volume.volume_guid));
            }
        }
    }

    if any_cancelled {
        Ok("cancelled".into())
    } else if !errors.is_empty() {
        if any_completed || any_partial {
            Ok("partial".into())
        } else {
            Err(errors.join("\n"))
        }
    } else {
        Ok("complete".into())
    }
}

fn set_progress(
    service: &UniversalIndexService,
    progress: UniversalIndexProgress,
) -> Result<(), String> {
    *service
        .progress
        .lock()
        .map_err(|_| "Universal index progress is unavailable.".to_string())? = progress;
    Ok(())
}

fn app_catalog_path(app: &AppHandle) -> Result<PathBuf, String> {
    let local_data = app
        .path()
        .app_local_data_dir()
        .map_err(|error| format!("Could not resolve Filemind Local AppData: {error}"))?;
    Ok(local_data.join("universal-index").join("catalog.sqlite3"))
}

fn open_catalog(app: &AppHandle) -> Result<Connection, String> {
    let path = app_catalog_path(app)?;
    let parent = path
        .parent()
        .ok_or("The universal catalog has no parent directory.")?;
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "Could not create universal catalog directory {}: {error}",
            parent.display()
        )
    })?;
    open_catalog_path(&path)
}

fn open_catalog_path(path: &Path) -> Result<Connection, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() || is_reparse_point(&metadata) => {
            return Err(format!(
                "Universal catalog path {} is not a regular file.",
                path.display()
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Could not inspect universal catalog {}: {error}",
                path.display()
            ));
        }
    }
    let mut connection = Connection::open(path).map_err(|error| {
        format!(
            "Could not open universal catalog {}: {error}",
            path.display()
        )
    })?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| format!("Could not configure universal catalog: {error}"))?;
    migrate_schema(&mut connection)?;
    Ok(connection)
}

fn migrate_schema(connection: &mut Connection) -> Result<(), String> {
    connection
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
        .map_err(|error| format!("Could not configure universal catalog: {error}"))?;
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|error| format!("Could not read universal catalog version: {error}"))?;
    if version > SCHEMA_VERSION {
        return Err(format!(
            "Universal catalog schema version {version} is newer than supported version {SCHEMA_VERSION}."
        ));
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }

    let transaction = connection
        .transaction()
        .map_err(|error| format!("Could not start universal catalog migration: {error}"))?;
    let migration = if version == 0 {
        "CREATE TABLE universal_volumes (
                volume_id TEXT PRIMARY KEY,
                volume_guid TEXT NOT NULL,
                serial_number INTEGER,
                label TEXT NOT NULL,
                file_system TEXT,
                volume_type TEXT NOT NULL,
                root_path TEXT NOT NULL,
                mount_points_json TEXT NOT NULL,
                available INTEGER NOT NULL,
                last_seen_unix INTEGER NOT NULL,
                last_index_started_unix INTEGER,
                last_index_completed_unix INTEGER,
                last_sync_unix INTEGER,
                last_index_status TEXT,
                last_error TEXT,
                root_file_reference TEXT,
                usn_journal_id TEXT,
                usn_checkpoint INTEGER,
                sync_status TEXT NOT NULL DEFAULT 'full_scan_required'
            );
            CREATE TABLE index_runs (
                run_id INTEGER PRIMARY KEY,
                volume_id TEXT NOT NULL REFERENCES universal_volumes(volume_id),
                started_unix INTEGER NOT NULL,
                completed_unix INTEGER,
                status TEXT NOT NULL,
                entries_indexed INTEGER NOT NULL DEFAULT 0,
                directories_visited INTEGER NOT NULL DEFAULT 0,
                error TEXT,
                usn_journal_id TEXT,
                usn_baseline_usn INTEGER
            );
            CREATE INDEX index_runs_volume_status_idx
                ON index_runs(volume_id, status, run_id DESC);
            CREATE TABLE index_queue (
                queue_id INTEGER PRIMARY KEY,
                run_id INTEGER NOT NULL REFERENCES index_runs(run_id) ON DELETE CASCADE,
                relative_path TEXT NOT NULL,
                status TEXT NOT NULL,
                UNIQUE(run_id, relative_path)
            );
            CREATE INDEX index_queue_pending_idx
                ON index_queue(run_id, status, queue_id);
            CREATE TABLE entries (
                entry_id INTEGER PRIMARY KEY,
                volume_id TEXT NOT NULL REFERENCES universal_volumes(volume_id),
                relative_path TEXT NOT NULL,
                full_path TEXT NOT NULL,
                name TEXT NOT NULL,
                extension TEXT,
                size INTEGER,
                created_unix INTEGER,
                modified_unix INTEGER,
                accessed_unix INTEGER,
                is_directory INTEGER NOT NULL,
                attributes INTEGER NOT NULL,
                indexed_unix INTEGER NOT NULL,
                present INTEGER NOT NULL DEFAULT 1,
                last_seen_run INTEGER,
                file_reference TEXT,
                parent_reference TEXT,
                UNIQUE(volume_id, relative_path)
            );
            CREATE INDEX entries_name_lookup_idx
                ON entries(present, name COLLATE NOCASE);
            CREATE INDEX entries_path_lookup_idx
                ON entries(present, full_path COLLATE NOCASE);
            CREATE INDEX entries_file_reference_idx
                ON entries(volume_id, file_reference, present);
            CREATE INDEX entries_parent_reference_idx
                ON entries(volume_id, parent_reference, present);
            CREATE TABLE pending_renames (
                volume_id TEXT NOT NULL REFERENCES universal_volumes(volume_id),
                file_reference TEXT NOT NULL,
                old_parent_reference TEXT NOT NULL,
                old_name TEXT NOT NULL,
                old_usn INTEGER NOT NULL,
                PRIMARY KEY(volume_id, file_reference)
            );
            CREATE TABLE excluded_directories (
                volume_id TEXT NOT NULL REFERENCES universal_volumes(volume_id),
                file_reference TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                full_path TEXT NOT NULL,
                last_seen_run INTEGER,
                PRIMARY KEY(volume_id, file_reference)
            );
            CREATE INDEX excluded_directories_path_idx
                ON excluded_directories(volume_id, relative_path);
            CREATE TABLE index_issues (
                issue_id INTEGER PRIMARY KEY,
                run_id INTEGER NOT NULL REFERENCES index_runs(run_id) ON DELETE CASCADE,
                relative_path TEXT NOT NULL,
                kind TEXT NOT NULL,
                message TEXT NOT NULL,
                recorded_unix INTEGER NOT NULL
            );
            CREATE INDEX index_issues_run_idx ON index_issues(run_id, issue_id);
            PRAGMA user_version=3;"
    } else if version == 1 {
        "ALTER TABLE universal_volumes ADD COLUMN root_file_reference TEXT;
        ALTER TABLE universal_volumes ADD COLUMN last_sync_unix INTEGER;
            ALTER TABLE universal_volumes ADD COLUMN usn_journal_id TEXT;
            ALTER TABLE universal_volumes ADD COLUMN usn_checkpoint INTEGER;
            ALTER TABLE universal_volumes ADD COLUMN sync_status TEXT NOT NULL DEFAULT 'full_scan_required';
            ALTER TABLE index_runs ADD COLUMN usn_journal_id TEXT;
            ALTER TABLE index_runs ADD COLUMN usn_baseline_usn INTEGER;
            ALTER TABLE entries ADD COLUMN file_reference TEXT;
            ALTER TABLE entries ADD COLUMN parent_reference TEXT;
            CREATE INDEX entries_file_reference_idx
                ON entries(volume_id, file_reference, present);
            CREATE INDEX entries_parent_reference_idx
                ON entries(volume_id, parent_reference, present);
            CREATE TABLE pending_renames (
                volume_id TEXT NOT NULL REFERENCES universal_volumes(volume_id),
                file_reference TEXT NOT NULL,
                old_parent_reference TEXT NOT NULL,
                old_name TEXT NOT NULL,
                old_usn INTEGER NOT NULL,
                PRIMARY KEY(volume_id, file_reference)
            );
            CREATE TABLE excluded_directories (
                volume_id TEXT NOT NULL REFERENCES universal_volumes(volume_id),
                file_reference TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                full_path TEXT NOT NULL,
                last_seen_run INTEGER,
                PRIMARY KEY(volume_id, file_reference)
            );
            CREATE INDEX excluded_directories_path_idx
                ON excluded_directories(volume_id, relative_path);
            PRAGMA user_version=3;"
    } else if version == 2 {
        "CREATE TABLE excluded_directories (
                volume_id TEXT NOT NULL REFERENCES universal_volumes(volume_id),
                file_reference TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                full_path TEXT NOT NULL,
                last_seen_run INTEGER,
                PRIMARY KEY(volume_id, file_reference)
            );
            CREATE INDEX excluded_directories_path_idx
                ON excluded_directories(volume_id, relative_path);
            PRAGMA user_version=3;"
    } else {
        return Err(format!(
            "No migration path from catalog schema version {version}."
        ));
    };
    transaction
        .execute_batch(migration)
        .map_err(|error| format!("Could not migrate universal catalog schema: {error}"))?;
    transaction
        .commit()
        .map_err(|error| format!("Could not commit universal catalog migration: {error}"))
}

fn refresh_volumes(
    connection: &mut Connection,
    discovered: &[DiscoveredVolume],
) -> Result<(), String> {
    let now = epoch();
    let discovered_ids: std::collections::HashSet<_> =
        discovered.iter().map(|volume| volume.id.as_str()).collect();
    let old_ids = {
        let mut statement = connection
            .prepare("SELECT volume_id FROM universal_volumes")
            .map_err(|error| format!("Could not read indexed volume identities: {error}"))?;
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| format!("Could not read indexed volume identities: {error}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("Could not read indexed volume identities: {error}"))?
    };
    let transaction = connection
        .transaction()
        .map_err(|error| format!("Could not update universal volume records: {error}"))?;
    for old_id in old_ids {
        if !discovered_ids.contains(old_id.as_str()) {
            transaction
                .execute(
                    "UPDATE universal_volumes SET available=0,last_error='Volume is disconnected' WHERE volume_id=?1",
                    [&old_id],
                )
                .map_err(|error| format!("Could not mark disconnected volume: {error}"))?;
        }
    }
    for volume in discovered {
        let mount_points = serde_json::to_string(&volume.mount_points)
            .map_err(|error| format!("Could not encode volume mount points: {error}"))?;
        transaction
            .execute(
                "INSERT INTO universal_volumes(
                    volume_id,volume_guid,serial_number,label,file_system,volume_type,
                    root_path,mount_points_json,available,last_seen_unix,last_error
                ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                ON CONFLICT(volume_id) DO UPDATE SET
                    volume_guid=excluded.volume_guid,
                    serial_number=excluded.serial_number,
                    label=excluded.label,
                    file_system=excluded.file_system,
                    volume_type=excluded.volume_type,
                    root_path=excluded.root_path,
                    mount_points_json=excluded.mount_points_json,
                    available=excluded.available,
                    last_seen_unix=excluded.last_seen_unix,
                    last_error=excluded.last_error",
                params![
                    volume.id,
                    volume.volume_guid,
                    volume.serial_number,
                    volume.label,
                    volume.file_system,
                    volume.volume_type,
                    volume.root_path.to_string_lossy(),
                    mount_points,
                    volume.available,
                    now,
                    volume.error
                ],
            )
            .map_err(|error| format!("Could not save volume {}: {error}", volume.volume_guid))?;
    }
    transaction
        .commit()
        .map_err(|error| format!("Could not commit universal volume discovery: {error}"))
}

fn read_volumes(connection: &Connection) -> Result<Vec<UniversalVolume>, String> {
    let mut statement = connection
        .prepare(
            "SELECT v.volume_id,v.volume_guid,v.serial_number,v.label,v.file_system,
                    v.volume_type,v.root_path,v.mount_points_json,v.available,v.last_error,
                    v.last_index_started_unix,v.last_index_completed_unix,v.last_sync_unix,
                    v.last_index_status,v.sync_status
             FROM universal_volumes v
             ORDER BY v.label COLLATE NOCASE,v.volume_guid",
        )
        .map_err(|error| format!("Could not read universal volumes: {error}"))?;
    statement
        .query_map([], |row| {
            let mounts_json: String = row.get(7)?;
            let mount_points = serde_json::from_str(&mounts_json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    7,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            Ok(UniversalVolume {
                id: row.get(0)?,
                volume_guid: row.get(1)?,
                serial_number: row.get(2)?,
                label: row.get(3)?,
                file_system: row.get(4)?,
                volume_type: row.get(5)?,
                root_path: row.get(6)?,
                mount_points,
                available: row.get(8)?,
                error: row.get(9)?,
                last_index_started_unix: row.get(10)?,
                last_index_completed_unix: row.get(11)?,
                last_sync_unix: row.get(12)?,
                last_index_status: row.get(13)?,
                sync_status: row.get(14)?,
            })
        })
        .map_err(|error| format!("Could not query universal volumes: {error}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Could not decode universal volume records: {error}"))
}

fn set_volume_error(connection: &Connection, volume_id: &str, error: &str) -> Result<(), String> {
    connection
        .execute(
            "UPDATE universal_volumes SET last_index_status='failed',last_error=?1 WHERE volume_id=?2",
            params![error, volume_id],
        )
        .map_err(|error| format!("Could not record volume indexing error: {error}"))?;
    Ok(())
}

fn set_sync_state(
    connection: &Connection,
    volume_id: &str,
    status: &str,
    error: Option<&str>,
) -> Result<(), String> {
    connection
        .execute(
            "UPDATE universal_volumes SET sync_status=?1,last_error=?2 WHERE volume_id=?3",
            params![status, error, volume_id],
        )
        .map_err(|error| format!("Could not record synchronization state: {error}"))?;
    Ok(())
}

fn register_excluded_directory(
    connection: &Connection,
    volume: &DiscoveredVolume,
    path: &Path,
    file_reference: &str,
    run_id: Option<i64>,
) -> Result<(), String> {
    let relative_path = relative_to_root(&volume.root_path, path);
    connection
        .execute(
            "INSERT INTO excluded_directories(
                volume_id,file_reference,relative_path,full_path,last_seen_run
             ) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(volume_id,file_reference) DO UPDATE SET
                relative_path=excluded.relative_path,full_path=excluded.full_path,
                last_seen_run=COALESCE(?5,excluded_directories.last_seen_run)",
            params![
                volume.id,
                file_reference,
                relative_path,
                path.to_string_lossy(),
                run_id
            ],
        )
        .map_err(|error| format!("Could not record excluded directory identity: {error}"))?;
    Ok(())
}

fn excluded_parent_path(
    connection: &Connection,
    volume_id: &str,
    file_reference: &str,
) -> Result<Option<PathBuf>, String> {
    connection
        .query_row(
            "SELECT full_path FROM excluded_directories
             WHERE volume_id=?1 AND file_reference=?2",
            params![volume_id, file_reference],
            |row| row.get::<_, String>(0).map(PathBuf::from),
        )
        .optional()
        .map_err(|error| format!("Could not resolve excluded USN parent: {error}"))
}

fn remove_excluded_directory(
    connection: &Connection,
    volume_id: &str,
    file_reference: &str,
) -> Result<(), String> {
    let path = connection
        .query_row(
            "SELECT relative_path FROM excluded_directories
             WHERE volume_id=?1 AND file_reference=?2",
            params![volume_id, file_reference],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| format!("Could not find excluded directory: {error}"))?;
    if let Some(path) = path {
        connection
            .execute(
                "DELETE FROM excluded_directories WHERE volume_id=?1 AND (
                    relative_path=?2 OR substr(relative_path,1,length(?2)+1)=?2 || '\\'
                 )",
                params![volume_id, path],
            )
            .map_err(|error| format!("Could not remove excluded directory identities: {error}"))?;
    }
    Ok(())
}

fn register_private_index_directories(
    connection: &Connection,
    volume: &DiscoveredVolume,
    private_data_dir: &Path,
    run_id: i64,
) -> Result<bool, String> {
    let needs_journal_identity = volume
        .file_system
        .as_deref()
        .is_some_and(|file_system| file_system.eq_ignore_ascii_case("NTFS"));
    for path in [
        private_data_dir.to_path_buf(),
        private_data_dir.join("universal-index"),
    ] {
        if !path_is_within(&path, &volume.root_path) {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !is_reparse_point(&metadata) => {}
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "Could not inspect Filemind's private index directory {}: {error}",
                    path.display()
                ));
            }
        }
        match usn::file_reference(&path) {
            Ok(reference) => register_excluded_directory(
                connection,
                volume,
                &path,
                &reference.to_string(),
                Some(run_id),
            )?,
            Err(_) if needs_journal_identity => return Ok(false),
            Err(_) => {}
        }
    }
    Ok(true)
}

struct IndexedDirectory {
    full_path: PathBuf,
    present: bool,
    attributes: u32,
}

fn resolve_parent_directory(
    connection: &Connection,
    volume_id: &str,
    parent_reference: &str,
    allow_missing: bool,
) -> Result<Option<IndexedDirectory>, String> {
    let root: (String, Option<String>) = connection
        .query_row(
            "SELECT root_path,root_file_reference FROM universal_volumes WHERE volume_id=?1",
            [volume_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|error| format!("Could not resolve volume root identity: {error}"))?;
    if root.1.as_deref() == Some(parent_reference) {
        return Ok(Some(IndexedDirectory {
            full_path: PathBuf::from(root.0),
            present: true,
            attributes: FILE_ATTRIBUTE_DIRECTORY,
        }));
    }

    let directory = connection
        .query_row(
            "SELECT full_path,present,attributes
             FROM entries
             WHERE volume_id=?1 AND file_reference=?2 AND is_directory=1
             ORDER BY present DESC,length(relative_path) LIMIT 1",
            params![volume_id, parent_reference],
            |row| {
                Ok(IndexedDirectory {
                    full_path: PathBuf::from(row.get::<_, String>(0)?),
                    present: row.get(1)?,
                    attributes: row.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|error| format!("Could not resolve USN parent directory: {error}"))?;
    let Some(directory) = directory else {
        return Ok(None);
    };
    if directory.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("USN event points inside a reparse directory.".into());
    }
    if !allow_missing && !directory.present {
        return Ok(None);
    }
    Ok(Some(directory))
}

fn event_path(
    parent: &IndexedDirectory,
    name: &str,
    root: &Path,
) -> Result<(PathBuf, String), String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['\\', '/', '\0']) {
        return Err("USN event contained an unsafe child name.".into());
    }
    let path = parent.full_path.join(name);
    if !path_is_within(&path, root) {
        return Err("USN event path escaped its indexed volume root.".into());
    }
    Ok((path.clone(), relative_to_root(root, &path)))
}

fn remove_indexed_path(
    connection: &Connection,
    volume_id: &str,
    relative_path: &str,
) -> Result<(), String> {
    connection
        .execute(
            "UPDATE entries SET present=0
             WHERE volume_id=?1 AND (
                 relative_path=?2 OR
                 substr(relative_path,1,length(?2)+1)=?2 || '\\'
             )",
            params![volume_id, relative_path],
        )
        .map_err(|error| format!("Could not mark deleted index path: {error}"))?;
    Ok(())
}

fn stored_entry_path(
    connection: &Connection,
    volume_id: &str,
    file_reference: &str,
    parent_reference: &str,
    name: &str,
) -> Result<Option<(String, String, bool)>, String> {
    connection
        .query_row(
            "SELECT relative_path,full_path,is_directory FROM entries
             WHERE volume_id=?1 AND file_reference=?2 AND parent_reference=?3
                AND name=?4 COLLATE NOCASE
             ORDER BY present DESC LIMIT 1",
            params![volume_id, file_reference, parent_reference, name],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|error| format!("Could not find indexed USN entry: {error}"))
}

fn rename_indexed_subtree(
    connection: &Connection,
    volume_id: &str,
    old_relative: &str,
    old_full: &str,
    new_relative: &str,
    new_full: &str,
    run_id: Option<i64>,
) -> Result<usize, String> {
    let rows = connection
        .execute(
            "UPDATE entries SET
                relative_path=?1 || substr(relative_path,length(?2)+1),
                full_path=?3 || substr(full_path,length(?4)+1),
                last_seen_run=COALESCE(?5,last_seen_run)
             WHERE volume_id=?6 AND (
                relative_path=?2 OR
                substr(relative_path,1,length(?2)+1)=?2 || '\\'
             )",
            params![
                new_relative,
                old_relative,
                new_full,
                old_full,
                run_id,
                volume_id
            ],
        )
        .map_err(|error| format!("Could not update renamed directory paths: {error}"))?;
    connection
        .execute(
            "UPDATE excluded_directories SET
                relative_path=?1 || substr(relative_path,length(?2)+1),
                full_path=?3 || substr(full_path,length(?4)+1)
             WHERE volume_id=?5 AND (
                relative_path=?2 OR
                substr(relative_path,1,length(?2)+1)=?2 || '\\'
             )",
            params![new_relative, old_relative, new_full, old_full, volume_id],
        )
        .map_err(|error| format!("Could not update excluded directory paths: {error}"))?;
    Ok(rows)
}

fn upsert_event_entry(
    connection: &Connection,
    volume: &DiscoveredVolume,
    path: &Path,
    private_data_dir: &Path,
    parent_reference: &str,
    file_reference: &str,
    run_id: Option<i64>,
) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let relative = relative_to_root(&volume.root_path, path);
            return remove_indexed_path(connection, &volume.id, &relative);
        }
        Err(error) => {
            return Err(format!(
                "Could not read changed file metadata at {}: {error}",
                path.display()
            ));
        }
    };
    let relative_path = relative_to_root(&volume.root_path, path);
    let is_directory = metadata.is_dir();
    let actual_reference = usn::file_reference(path)
        .map_err(|error| format!("Could not validate changed file identity: {error}"))?;
    if actual_reference.to_string() != file_reference {
        return Err(format!(
            "File identity changed while replaying USN event at {}.",
            path.display()
        ));
    }
    if is_reparse_point(&metadata)
        || path_is_within(path, private_data_dir)
        || (is_directory && excluded_directory(path, private_data_dir))
    {
        if is_directory {
            register_excluded_directory(connection, volume, path, file_reference, run_id)?;
        }
        return remove_indexed_path(connection, &volume.id, &relative_path);
    }

    let record = make_entry_record(
        &volume.root_path,
        path,
        &metadata,
        is_directory,
        Some(parent_reference.to_string()),
        Some(file_reference.to_string()),
    );
    connection
        .execute(
            "INSERT INTO entries(
                volume_id,relative_path,full_path,name,extension,size,created_unix,
                modified_unix,accessed_unix,is_directory,attributes,indexed_unix,
                present,last_seen_run,file_reference,parent_reference
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,1,?13,?14,?15)
             ON CONFLICT(volume_id,relative_path) DO UPDATE SET
                full_path=excluded.full_path,name=excluded.name,extension=excluded.extension,
                size=excluded.size,created_unix=excluded.created_unix,
                modified_unix=excluded.modified_unix,accessed_unix=excluded.accessed_unix,
                is_directory=excluded.is_directory,attributes=excluded.attributes,
                indexed_unix=excluded.indexed_unix,present=1,
                last_seen_run=COALESCE(?13,entries.last_seen_run),
                file_reference=excluded.file_reference,parent_reference=excluded.parent_reference",
            params![
                volume.id,
                record.relative_path,
                record.full_path,
                record.name,
                record.extension,
                record.size,
                record.created_unix,
                record.modified_unix,
                record.accessed_unix,
                record.is_directory,
                record.attributes,
                epoch(),
                run_id,
                record.file_reference,
                record.parent_reference
            ],
        )
        .map_err(|error| format!("Could not save changed entry metadata: {error}"))?;
    Ok(())
}

fn apply_excluded_parent_event(
    transaction: &Transaction<'_>,
    volume: &DiscoveredVolume,
    event: &usn::UsnEvent,
    run_id: Option<i64>,
    parent_path: PathBuf,
) -> Result<(), String> {
    if event.reason & (USN_REASON_RENAME_OLD_NAME | USN_REASON_RENAME_NEW_NAME) != 0 {
        return Err(
            "A rename crossed an excluded directory boundary; full reconciliation is required."
                .into(),
        );
    }

    if event.reason & USN_REASON_FILE_DELETE != 0 {
        if event.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            remove_excluded_directory(transaction, &volume.id, &event.file_reference.to_string())?;
        }
        return Ok(());
    }

    let relevant =
        USN_REASON_FILE_CREATE | USN_REASON_BASIC_INFO_CHANGE | USN_REASON_REPARSE_POINT_CHANGE;
    if event.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && event.reason & relevant != 0 {
        let parent = IndexedDirectory {
            full_path: parent_path,
            present: true,
            attributes: FILE_ATTRIBUTE_DIRECTORY,
        };
        let (path, _) = event_path(&parent, &event.name, &volume.root_path)?;
        register_excluded_directory(
            transaction,
            volume,
            &path,
            &event.file_reference.to_string(),
            run_id,
        )?;
    }
    Ok(())
}

fn apply_usn_event(
    transaction: &Transaction<'_>,
    volume: &DiscoveredVolume,
    private_data_dir: &Path,
    event: &usn::UsnEvent,
    run_id: Option<i64>,
) -> Result<(), String> {
    if event.reason & USN_REASON_HARD_LINK_CHANGE != 0 {
        return Err("Hard-link changes require a full volume reconciliation.".into());
    }
    let file_reference = event.file_reference.to_string();
    let parent_reference = event.parent_reference.to_string();
    if let Some(parent_path) = excluded_parent_path(transaction, &volume.id, &parent_reference)? {
        return apply_excluded_parent_event(transaction, volume, event, run_id, parent_path);
    }

    if event.reason & USN_REASON_RENAME_OLD_NAME != 0 {
        resolve_parent_directory(transaction, &volume.id, &parent_reference, true)?
            .ok_or_else(|| "Could not resolve old-name parent from the catalog.".to_string())?;
        transaction
            .execute(
                "INSERT INTO pending_renames(
                    volume_id,file_reference,old_parent_reference,old_name,old_usn
                 ) VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(volume_id,file_reference) DO UPDATE SET
                    old_parent_reference=excluded.old_parent_reference,
                    old_name=excluded.old_name,old_usn=excluded.old_usn",
                params![
                    volume.id,
                    file_reference,
                    parent_reference,
                    event.name,
                    event.usn
                ],
            )
            .map_err(|error| format!("Could not persist pending rename: {error}"))?;
        return Ok(());
    }

    let parent = resolve_parent_directory(
        transaction,
        &volume.id,
        &parent_reference,
        event.reason & USN_REASON_FILE_DELETE != 0,
    )?
    .ok_or_else(|| "Could not resolve changed-file parent from the catalog.".to_string())?;
    let (path, relative_path) = event_path(&parent, &event.name, &volume.root_path)?;
    if path_is_within(&path, private_data_dir)
        && event.reason & (USN_REASON_RENAME_OLD_NAME | USN_REASON_RENAME_NEW_NAME) == 0
    {
        if event.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            if event.reason & USN_REASON_FILE_DELETE != 0 {
                remove_excluded_directory(transaction, &volume.id, &file_reference)?;
            } else {
                register_excluded_directory(transaction, volume, &path, &file_reference, run_id)?;
            }
        }
        return remove_indexed_path(transaction, &volume.id, &relative_path);
    }

    if event.reason & USN_REASON_RENAME_NEW_NAME != 0 {
        let pending = transaction
            .query_row(
                "SELECT old_parent_reference,old_name FROM pending_renames
                 WHERE volume_id=?1 AND file_reference=?2",
                params![volume.id, file_reference],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| format!("Could not read pending rename pair: {error}"))?
            .ok_or_else(|| "Rename-new event has no persisted rename-old pair.".to_string())?;
        let old_parent = resolve_parent_directory(transaction, &volume.id, &pending.0, true)?
            .ok_or_else(|| "Could not resolve rename-old parent from the catalog.".to_string())?;
        event_path(&old_parent, &pending.1, &volume.root_path)?;
        let old = stored_entry_path(
            transaction,
            &volume.id,
            &file_reference,
            &pending.0,
            &pending.1,
        )?
        .ok_or_else(|| "Rename-old entry is absent from the catalog.".to_string())?;
        let rows = rename_indexed_subtree(
            transaction,
            &volume.id,
            &old.0,
            &old.1,
            &relative_path,
            &path.to_string_lossy(),
            run_id,
        )?;
        if rows == 0 {
            return Err("Rename event did not update an indexed entry.".into());
        }
        transaction
            .execute(
                "DELETE FROM pending_renames WHERE volume_id=?1 AND file_reference=?2",
                params![volume.id, file_reference],
            )
            .map_err(|error| format!("Could not clear completed rename pair: {error}"))?;
        let excluded_target = path_is_within(&path, private_data_dir)
            || (event.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
                && excluded_directory(&path, private_data_dir));
        if excluded_target || event.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            if event.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                register_excluded_directory(transaction, volume, &path, &file_reference, run_id)?;
            }
            return remove_indexed_path(transaction, &volume.id, &relative_path);
        }
        return upsert_event_entry(
            transaction,
            volume,
            &path,
            private_data_dir,
            &parent_reference,
            &file_reference,
            run_id,
        );
    }

    if event.reason & USN_REASON_FILE_DELETE != 0 {
        transaction
            .execute(
                "DELETE FROM pending_renames WHERE volume_id=?1 AND file_reference=?2",
                params![volume.id, file_reference],
            )
            .map_err(|error| format!("Could not clear deleted rename state: {error}"))?;
        if event.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            remove_excluded_directory(transaction, &volume.id, &file_reference)?;
        }
        let relative_path = stored_entry_path(
            transaction,
            &volume.id,
            &file_reference,
            &parent_reference,
            &event.name,
        )?
        .map(|entry| entry.0)
        .unwrap_or(relative_path);
        return remove_indexed_path(transaction, &volume.id, &relative_path);
    }

    let relevant = USN_REASON_FILE_CREATE
        | USN_REASON_DATA_OVERWRITE
        | USN_REASON_DATA_EXTEND
        | USN_REASON_DATA_TRUNCATION
        | USN_REASON_BASIC_INFO_CHANGE
        | USN_REASON_REPARSE_POINT_CHANGE;
    if event.reason & relevant == 0 {
        return Ok(());
    }
    let excluded_target = path_is_within(&path, private_data_dir)
        || (event.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
            && excluded_directory(&path, private_data_dir))
        || event.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    if excluded_target {
        if event.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            register_excluded_directory(transaction, volume, &path, &file_reference, run_id)?;
        }
        return remove_indexed_path(transaction, &volume.id, &relative_path);
    }
    upsert_event_entry(
        transaction,
        volume,
        &path,
        private_data_dir,
        &parent_reference,
        &file_reference,
        run_id,
    )
}

fn synchronize_volume(
    connection: &mut Connection,
    volume: &DiscoveredVolume,
    private_data_dir: &Path,
    cancel_requested: &AtomicBool,
    report_progress: impl FnMut(UniversalIndexProgress) -> Result<(), String>,
) -> Result<RunStatus, String> {
    let active_full_run: bool = connection
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM index_runs WHERE volume_id=?1
                    AND status IN ('running','interrupted','cancelled')
             )",
            [&volume.id],
            |row| row.get(0),
        )
        .map_err(|error| format!("Could not inspect index recovery state: {error}"))?;

    if !active_full_run
        && volume
            .file_system
            .as_deref()
            .is_some_and(|file_system| file_system.eq_ignore_ascii_case("NTFS"))
    {
        if let Ok(current_journal) = usn::query_journal(&volume.volume_guid) {
            let saved = connection
                .query_row(
                    "SELECT usn_journal_id,usn_checkpoint,sync_status
                     FROM universal_volumes WHERE volume_id=?1",
                    [&volume.id],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<i64>>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .map_err(|error| format!("Could not read USN checkpoint: {error}"))?;
            let checkpoint = saved
                .0
                .and_then(|journal_id| journal_id.parse::<u64>().ok())
                .zip(saved.1)
                .map(|(journal_id, usn)| JournalCheckpoint { journal_id, usn });
            let resumable_status = matches!(
                saved.2.as_str(),
                "journal_ready" | "replaying" | "interrupted"
            );
            let checkpoint_valid = checkpoint.is_some_and(|checkpoint| {
                usn::checkpoint_is_contiguous(
                    checkpoint.journal_id,
                    checkpoint.usn,
                    &current_journal,
                )
            });
            if resumable_status && checkpoint_valid {
                let checkpoint = checkpoint.expect("validated checkpoint");
                match replay_from_baseline(
                    connection,
                    volume,
                    private_data_dir,
                    None,
                    checkpoint,
                    cancel_requested,
                ) {
                    Ok(true) => return Ok(RunStatus::Complete),
                    Ok(false) => return Ok(RunStatus::Cancelled),
                    Err(error) => {
                        set_sync_state(connection, &volume.id, "full_scan_required", Some(&error))?;
                        if fs::read_dir(&volume.root_path).is_err() {
                            return Err(error);
                        }
                    }
                }
            } else if checkpoint.is_some() && resumable_status {
                set_sync_state(
                    connection,
                    &volume.id,
                    "full_scan_required",
                    Some(
                        "USN Journal ID changed or its checkpoint expired; full reconciliation required.",
                    ),
                )?;
            }
        }
    }

    index_volume(
        connection,
        volume,
        private_data_dir,
        cancel_requested,
        report_progress,
    )
}

fn commit_usn_batch(
    connection: &Connection,
    volume: &DiscoveredVolume,
    private_data_dir: &Path,
    batch: &usn::UsnBatch,
    start_usn: i64,
    journal_id: u64,
    run_id: Option<i64>,
) -> Result<(), String> {
    if batch.next_usn < start_usn
        || batch
            .events
            .iter()
            .any(|event| event.usn < start_usn || event.usn > batch.next_usn)
    {
        return Err("USN event batch does not match its checkpoint range.".into());
    }

    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| format!("Could not begin USN event transaction: {error}"))?;
    for event in &batch.events {
        apply_usn_event(&transaction, volume, private_data_dir, event, run_id)?;
    }
    let updated = transaction
        .execute(
            "UPDATE universal_volumes SET usn_journal_id=?1,usn_checkpoint=?2,
                sync_status='replaying'
             WHERE volume_id=?3
                AND (usn_journal_id IS NULL OR usn_journal_id=?1)
                AND (usn_checkpoint IS NULL OR usn_checkpoint<=?4)",
            params![journal_id.to_string(), batch.next_usn, volume.id, start_usn],
        )
        .map_err(|error| format!("Could not persist USN checkpoint: {error}"))?;
    if updated != 1 {
        return Err("USN checkpoint changed concurrently; replay must restart.".into());
    }
    transaction
        .commit()
        .map_err(|error| format!("Could not commit USN event batch: {error}"))
}

fn replay_from_baseline(
    connection: &mut Connection,
    volume: &DiscoveredVolume,
    private_data_dir: &Path,
    run_id: Option<i64>,
    baseline: JournalCheckpoint,
    cancel_requested: &AtomicBool,
) -> Result<bool, String> {
    let initial_journal = usn::query_journal(&volume.volume_guid)
        .map_err(|error| format!("Could not query USN Journal before replay: {error}"))?;
    let mut cursor = baseline.usn;
    if !usn::checkpoint_is_contiguous(baseline.journal_id, cursor, &initial_journal) {
        return Err("USN Journal changed or rolled over before replay.".into());
    }
    if run_id.is_some() {
        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| format!("Could not prepare full-scan journal replay: {error}"))?;
        transaction
            .execute(
                "UPDATE universal_volumes SET usn_journal_id=NULL,usn_checkpoint=NULL,
                    sync_status='replaying',last_error=NULL WHERE volume_id=?1",
                [&volume.id],
            )
            .map_err(|error| format!("Could not reset checkpoint after full scan: {error}"))?;
        transaction
            .execute(
                "DELETE FROM pending_renames WHERE volume_id=?1",
                [&volume.id],
            )
            .map_err(|error| format!("Could not reset pending renames after full scan: {error}"))?;
        transaction
            .commit()
            .map_err(|error| format!("Could not prepare full-scan journal replay: {error}"))?;
    } else {
        set_sync_state(connection, &volume.id, "replaying", None)?;
    }

    loop {
        if cancel_requested.load(Ordering::Acquire) {
            set_sync_state(connection, &volume.id, "interrupted", None)?;
            return Ok(false);
        }
        let current_journal = usn::query_journal(&volume.volume_guid)
            .map_err(|error| format!("Could not query USN Journal during replay: {error}"))?;
        if !usn::checkpoint_is_contiguous(baseline.journal_id, cursor, &current_journal) {
            return Err("USN Journal continuity was lost during replay.".into());
        }
        if cursor >= current_journal.next_usn {
            break;
        }
        let response = usn::read_journal_batch(&volume.volume_guid, cursor, baseline.journal_id)
            .map_err(|error| format!("Could not read USN Journal: {error}"))?;
        let batch = usn::decode_batch(&response)?;
        if batch.next_usn < cursor || (batch.next_usn == cursor && batch.events.is_empty()) {
            return Err("USN Journal reader made no forward progress.".into());
        }
        if batch
            .events
            .iter()
            .any(|event| event.usn < cursor || event.usn > batch.next_usn)
        {
            return Err("USN Journal batch contained an out-of-range event.".into());
        }
        let revalidated_journal = usn::query_journal(&volume.volume_guid)
            .map_err(|error| format!("Could not revalidate USN Journal: {error}"))?;
        if !usn::checkpoint_is_contiguous(baseline.journal_id, batch.next_usn, &revalidated_journal)
        {
            return Err("USN Journal continuity was lost during replay.".into());
        }

        commit_usn_batch(
            connection,
            volume,
            private_data_dir,
            &batch,
            cursor,
            baseline.journal_id,
            run_id,
        )?;
        cursor = batch.next_usn;
    }

    let final_journal = usn::query_journal(&volume.volume_guid)
        .map_err(|error| format!("Could not verify completed USN replay: {error}"))?;
    if !usn::checkpoint_is_contiguous(baseline.journal_id, cursor, &final_journal) {
        return Err("USN Journal continuity was lost before synchronization completed.".into());
    }
    let pending_renames: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pending_renames WHERE volume_id=?1",
            [&volume.id],
            |row| row.get(0),
        )
        .map_err(|error| format!("Could not validate pending rename pairs: {error}"))?;
    if pending_renames != 0 {
        return Err(
            "USN replay ended with an unpaired rename; full reconciliation is required.".into(),
        );
    }

    connection
        .execute(
            "UPDATE universal_volumes SET usn_journal_id=?1,usn_checkpoint=?2,
                sync_status='journal_ready',last_error=NULL,last_sync_unix=?3
             WHERE volume_id=?4",
            params![baseline.journal_id.to_string(), cursor, epoch(), volume.id],
        )
        .map_err(|error| format!("Could not finalize USN synchronization: {error}"))?;
    Ok(true)
}

fn index_volume(
    connection: &mut Connection,
    volume: &DiscoveredVolume,
    private_data_dir: &Path,
    cancel_requested: &AtomicBool,
    mut report_progress: impl FnMut(UniversalIndexProgress) -> Result<(), String>,
) -> Result<RunStatus, String> {
    let (journal, journal_error) = if volume
        .file_system
        .as_deref()
        .is_some_and(|file_system| file_system.eq_ignore_ascii_case("NTFS"))
    {
        match usn::query_journal(&volume.volume_guid) {
            Ok(journal) => (Some(journal), None),
            Err(error) => (None, Some(format!("USN Journal unavailable: {error}"))),
        }
    } else {
        (
            None,
            Some("USN Journal synchronization is supported only for NTFS.".into()),
        )
    };
    let (run_id, baseline) = prepare_run(connection, &volume.id, journal.as_ref())?;
    let root_file_reference = usn::file_reference(&volume.root_path)
        .ok()
        .map(|reference| reference.to_string());
    connection
        .execute(
            "UPDATE universal_volumes SET root_file_reference=?1 WHERE volume_id=?2",
            params![root_file_reference, volume.id],
        )
        .map_err(|error| format!("Could not store volume-root file identity: {error}"))?;
    let excluded_identity_missing =
        !register_private_index_directories(connection, volume, private_data_dir, run_id)?;
    let root_identity_missing = volume
        .file_system
        .as_deref()
        .is_some_and(|file_system| file_system.eq_ignore_ascii_case("NTFS"))
        && root_file_reference.is_none();
    let (entries_indexed, directories_visited): (i64, i64) = connection
        .query_row(
            "SELECT entries_indexed,directories_visited FROM index_runs WHERE run_id=?1",
            [run_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|error| format!("Could not restore index progress: {error}"))?;
    let mut progress = UniversalIndexProgress {
        status: "indexing".into(),
        volume_id: Some(volume.id.clone()),
        current_path: Some(volume.root_path.to_string_lossy().into_owned()),
        entries_indexed: entries_indexed.max(0) as u64,
        directories_visited: directories_visited.max(0) as u64,
        ..UniversalIndexProgress::default()
    };
    report_progress(progress.clone())?;
    let mut incomplete = root_identity_missing || excluded_identity_missing;
    if root_identity_missing {
        record_issue(
            connection,
            run_id,
            "",
            "file_identity",
            "Windows could not read the volume-root file reference.",
        )?;
    }
    if excluded_identity_missing {
        record_issue(
            connection,
            run_id,
            "",
            "file_identity",
            "Windows could not record a private-directory identity for journal filtering.",
        )?;
    }

    loop {
        if cancel_requested.load(Ordering::Acquire) {
            finish_run(connection, run_id, RunStatus::Cancelled, &progress, None)?;
            return Ok(RunStatus::Cancelled);
        }
        let next = connection
            .query_row(
                "SELECT queue_id,relative_path FROM index_queue
                 WHERE run_id=?1 AND status='pending' ORDER BY queue_id LIMIT 1",
                [run_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| format!("Could not read pending index directory: {error}"))?;
        let Some((queue_id, relative_dir)) = next else {
            break;
        };
        connection
            .execute(
                "UPDATE index_queue SET status='in_progress' WHERE queue_id=?1",
                [queue_id],
            )
            .map_err(|error| format!("Could not mark index directory in progress: {error}"))?;

        let directory = if relative_dir.is_empty() {
            volume.root_path.clone()
        } else {
            volume.root_path.join(&relative_dir)
        };
        progress.current_path = Some(directory.to_string_lossy().into_owned());
        progress.directories_visited += 1;
        report_progress(progress.clone())?;

        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() && !is_reparse_point(&metadata) => {}
            Ok(_) => {
                record_issue(
                    connection,
                    run_id,
                    &relative_dir,
                    "reparse_or_type",
                    "Directory is no longer a normal directory.",
                )?;
                incomplete = true;
                mark_queue_done(connection, queue_id)?;
                continue;
            }
            Err(error) => {
                record_issue(
                    connection,
                    run_id,
                    &relative_dir,
                    "directory",
                    &error.to_string(),
                )?;
                incomplete = true;
                mark_queue_done(connection, queue_id)?;
                continue;
            }
        };
        let parent_reference = usn::file_reference(&directory)
            .ok()
            .map(|reference| reference.to_string());
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                record_issue(
                    connection,
                    run_id,
                    &relative_dir,
                    "directory",
                    &error.to_string(),
                )?;
                incomplete = true;
                mark_queue_done(connection, queue_id)?;
                continue;
            }
        };

        let mut batch = Vec::with_capacity(WRITE_BATCH_SIZE);
        for entry in entries {
            if cancel_requested.load(Ordering::Acquire) {
                flush_batch(
                    connection,
                    run_id,
                    &volume.id,
                    &mut batch,
                    &mut progress,
                    &mut report_progress,
                )?;
                finish_run(connection, run_id, RunStatus::Cancelled, &progress, None)?;
                return Ok(RunStatus::Cancelled);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    record_issue(
                        connection,
                        run_id,
                        &relative_dir,
                        "entry",
                        &error.to_string(),
                    )?;
                    incomplete = true;
                    continue;
                }
            };
            let entry_path = entry.path();
            let metadata = match fs::symlink_metadata(&entry_path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    let relative_path = relative_to_root(&volume.root_path, &entry_path);
                    record_issue(
                        connection,
                        run_id,
                        &relative_path,
                        "entry",
                        &error.to_string(),
                    )?;
                    incomplete = true;
                    continue;
                }
            };
            let is_directory = metadata.is_dir();
            let excluded = is_directory && excluded_directory(&entry_path, private_data_dir);
            if is_directory && (is_reparse_point(&metadata) || excluded) {
                if let Ok(reference) = usn::file_reference(&entry_path) {
                    register_excluded_directory(
                        connection,
                        volume,
                        &entry_path,
                        &reference.to_string(),
                        Some(run_id),
                    )?;
                } else if volume
                    .file_system
                    .as_deref()
                    .is_some_and(|file_system| file_system.eq_ignore_ascii_case("NTFS"))
                {
                    incomplete = true;
                    let relative_path = relative_to_root(&volume.root_path, &entry_path);
                    record_issue(
                        connection,
                        run_id,
                        &relative_path,
                        "file_identity",
                        "Windows could not record the excluded directory identity needed for journal filtering.",
                    )?;
                }
                continue;
            }
            if is_reparse_point(&metadata) {
                continue;
            }

            let relative_path = relative_to_root(&volume.root_path, &entry_path);
            let record = make_entry_record(
                &volume.root_path,
                &entry_path,
                &metadata,
                is_directory,
                parent_reference.clone(),
                usn::file_reference(&entry_path)
                    .ok()
                    .map(|reference| reference.to_string()),
            );
            if volume
                .file_system
                .as_deref()
                .is_some_and(|file_system| file_system.eq_ignore_ascii_case("NTFS"))
                && (record.file_reference.is_none() || record.parent_reference.is_none())
            {
                record_issue(
                    connection,
                    run_id,
                    &relative_path,
                    "file_identity",
                    "Windows could not read the file reference needed for journal synchronization.",
                )?;
                incomplete = true;
            }
            batch.push((record, is_directory.then_some(relative_path)));
            if batch.len() >= WRITE_BATCH_SIZE {
                flush_batch(
                    connection,
                    run_id,
                    &volume.id,
                    &mut batch,
                    &mut progress,
                    &mut report_progress,
                )?;
            }
        }
        flush_batch(
            connection,
            run_id,
            &volume.id,
            &mut batch,
            &mut progress,
            &mut report_progress,
        )?;
        mark_queue_done(connection, queue_id)?;
    }

    let mut status = if incomplete {
        RunStatus::Partial
    } else {
        RunStatus::Complete
    };
    if status == RunStatus::Complete {
        if let Some(baseline) = baseline {
            match replay_from_baseline(
                connection,
                volume,
                private_data_dir,
                Some(run_id),
                baseline,
                cancel_requested,
            ) {
                Ok(true) => set_sync_state(connection, &volume.id, "journal_ready", None)?,
                Ok(false) => status = RunStatus::Cancelled,
                Err(error) => {
                    status = RunStatus::Partial;
                    set_sync_state(connection, &volume.id, "full_scan_required", Some(&error))?;
                    finish_run(connection, run_id, status, &progress, Some(&error))?;
                    return Ok(status);
                }
            }
        } else {
            set_sync_state(
                connection,
                &volume.id,
                "full_scan_only",
                journal_error.as_deref(),
            )?;
        }
    } else {
        set_sync_state(
            connection,
            &volume.id,
            "full_scan_required",
            Some("The full scan was incomplete."),
        )?;
    }
    finish_run(connection, run_id, status, &progress, None)?;
    Ok(status)
}

fn prepare_run(
    connection: &Connection,
    volume_id: &str,
    current_journal: Option<&usn::JournalInfo>,
) -> Result<(i64, Option<JournalCheckpoint>), String> {
    let resumable = connection
        .query_row(
            "SELECT run_id,status,usn_journal_id,usn_baseline_usn FROM index_runs
             WHERE volume_id=?1 AND status IN ('running','interrupted','cancelled')
             ORDER BY run_id DESC LIMIT 1",
            [volume_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|error| format!("Could not inspect previous index run: {error}"))?;

    if let Some((run_id, previous_status, journal_id, baseline_usn)) = resumable {
        let previous_baseline = journal_id
            .and_then(|journal_id| journal_id.parse::<u64>().ok())
            .zip(baseline_usn)
            .map(|(journal_id, usn)| JournalCheckpoint { journal_id, usn });
        let baseline = current_journal.and_then(|current| {
            previous_baseline
                .filter(|saved| usn::checkpoint_is_contiguous(saved.journal_id, saved.usn, current))
                .or(Some(JournalCheckpoint {
                    journal_id: current.journal_id,
                    usn: current.next_usn,
                }))
        });
        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| format!("Could not resume index run: {error}"))?;
        if previous_status == "running" {
            transaction
                .execute(
                    "UPDATE index_runs SET status='interrupted',completed_unix=?1
                     WHERE run_id=?2",
                    params![epoch(), run_id],
                )
                .map_err(|error| format!("Could not recover interrupted run: {error}"))?;
        }
        transaction
            .execute(
                "UPDATE index_queue SET status='pending'
                 WHERE run_id=?1",
                [run_id],
            )
            .map_err(|error| format!("Could not recover queued directories: {error}"))?;
        transaction
            .execute(
                "UPDATE index_runs SET usn_journal_id=?1,usn_baseline_usn=?2 WHERE run_id=?3",
                params![
                    baseline.map(|checkpoint| checkpoint.journal_id.to_string()),
                    baseline.map(|checkpoint| checkpoint.usn),
                    run_id
                ],
            )
            .map_err(|error| format!("Could not reset index journal baseline: {error}"))?;
        transaction
            .execute(
                "UPDATE universal_volumes SET sync_status='full_scan' WHERE volume_id=?1",
                [volume_id],
            )
            .map_err(|error| format!("Could not mark full-volume recovery: {error}"))?;
        transaction
            .execute(
                "UPDATE index_runs SET status='running',completed_unix=NULL,error=NULL
                 WHERE run_id=?1",
                [run_id],
            )
            .map_err(|error| format!("Could not resume index run: {error}"))?;
        transaction
            .execute(
                "UPDATE universal_volumes SET last_index_started_unix=?1,last_index_status='running',last_error=NULL
                 WHERE volume_id=?2",
                params![epoch(), volume_id],
            )
            .map_err(|error| format!("Could not update volume indexing state: {error}"))?;
        transaction
            .commit()
            .map_err(|error| format!("Could not commit index recovery: {error}"))?;
        return Ok((run_id, baseline));
    }

    let baseline = current_journal.map(|journal| JournalCheckpoint {
        journal_id: journal.journal_id,
        usn: journal.next_usn,
    });
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| format!("Could not start index run: {error}"))?;
    transaction
        .execute(
            "INSERT INTO index_runs(
                volume_id,started_unix,status,usn_journal_id,usn_baseline_usn
             ) VALUES(?1,?2,'running',?3,?4)",
            params![
                volume_id,
                epoch(),
                baseline.map(|checkpoint| checkpoint.journal_id.to_string()),
                baseline.map(|checkpoint| checkpoint.usn)
            ],
        )
        .map_err(|error| format!("Could not create index run: {error}"))?;
    let run_id = transaction.last_insert_rowid();
    transaction
        .execute(
            "INSERT INTO index_queue(run_id,relative_path,status) VALUES(?1,'','pending')",
            [run_id],
        )
        .map_err(|error| format!("Could not queue volume root: {error}"))?;
    transaction
        .execute(
            "UPDATE universal_volumes SET last_index_started_unix=?1,last_index_status='running',last_error=NULL
             WHERE volume_id=?2",
            params![epoch(), volume_id],
        )
        .map_err(|error| format!("Could not update volume indexing state: {error}"))?;
    transaction
        .execute(
            "UPDATE universal_volumes SET sync_status='full_scan' WHERE volume_id=?1",
            [volume_id],
        )
        .map_err(|error| format!("Could not mark full-volume indexing: {error}"))?;
    transaction
        .commit()
        .map_err(|error| format!("Could not commit new index run: {error}"))?;
    Ok((run_id, baseline))
}

fn flush_batch(
    connection: &Connection,
    run_id: i64,
    volume_id: &str,
    batch: &mut Vec<(EntryRecord, Option<String>)>,
    progress: &mut UniversalIndexProgress,
    report_progress: &mut impl FnMut(UniversalIndexProgress) -> Result<(), String>,
) -> Result<(), String> {
    if batch.is_empty() {
        return Ok(());
    }
    let batch_size = batch.len() as u64;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| format!("Could not start universal index batch: {error}"))?;
    let now = epoch();
    for (entry, child_directory) in batch.drain(..) {
        transaction
            .execute(
                "INSERT INTO entries(
                    volume_id,relative_path,full_path,name,extension,size,created_unix,
                    modified_unix,accessed_unix,is_directory,attributes,
                    indexed_unix,present,last_seen_run,file_reference,parent_reference
                ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,1,?13,?14,?15)
                ON CONFLICT(volume_id,relative_path) DO UPDATE SET
                    full_path=excluded.full_path,name=excluded.name,extension=excluded.extension,
                    size=excluded.size,created_unix=excluded.created_unix,
                    modified_unix=excluded.modified_unix,accessed_unix=excluded.accessed_unix,
                    is_directory=excluded.is_directory,attributes=excluded.attributes,
                    indexed_unix=excluded.indexed_unix,present=1,last_seen_run=excluded.last_seen_run,
                    file_reference=excluded.file_reference,parent_reference=excluded.parent_reference",
                params![
                    volume_id,
                    entry.relative_path,
                    entry.full_path,
                    entry.name,
                    entry.extension,
                    entry.size,
                    entry.created_unix,
                    entry.modified_unix,
                    entry.accessed_unix,
                    entry.is_directory,
                    entry.attributes,
                    now,
                    run_id,
                    entry.file_reference,
                    entry.parent_reference
                ],
            )
            .map_err(|error| format!("Could not save indexed entry: {error}"))?;
        if entry.is_directory {
            if let Some(file_reference) = entry.file_reference.as_deref() {
                transaction
                    .execute(
                        "DELETE FROM excluded_directories
                         WHERE volume_id=?1 AND file_reference=?2",
                        params![volume_id, file_reference],
                    )
                    .map_err(|error| {
                        format!("Could not refresh indexed directory boundary: {error}")
                    })?;
            }
        }
        if let Some(child_directory) = child_directory {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO index_queue(run_id,relative_path,status)
                     VALUES(?1,?2,'pending')",
                    params![run_id, child_directory],
                )
                .map_err(|error| format!("Could not queue child directory: {error}"))?;
        }
        progress.entries_indexed += 1;
    }
    transaction
        .execute(
            "UPDATE index_runs SET entries_indexed=entries_indexed+?1,
                directories_visited=?2 WHERE run_id=?3",
            params![
                sqlite_count(batch_size),
                sqlite_count(progress.directories_visited),
                run_id
            ],
        )
        .map_err(|error| format!("Could not update index run counters: {error}"))?;
    transaction
        .commit()
        .map_err(|error| format!("Could not commit universal index batch: {error}"))?;
    report_progress(progress.clone())
}

fn mark_queue_done(connection: &Connection, queue_id: i64) -> Result<(), String> {
    connection
        .execute(
            "UPDATE index_queue SET status='done' WHERE queue_id=?1",
            [queue_id],
        )
        .map_err(|error| format!("Could not complete indexed directory: {error}"))?;
    Ok(())
}

fn finish_run(
    connection: &Connection,
    run_id: i64,
    status: RunStatus,
    progress: &UniversalIndexProgress,
    error: Option<&str>,
) -> Result<(), String> {
    let status_name = match status {
        RunStatus::Complete => "complete",
        RunStatus::Partial => "partial",
        RunStatus::Cancelled => "cancelled",
    };
    let completed = (status != RunStatus::Cancelled).then(epoch);
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| format!("Could not finalize index run: {error}"))?;
    transaction
        .execute(
            "UPDATE index_runs SET status=?1,completed_unix=?2,error=?3,
                entries_indexed=?4,directories_visited=?5 WHERE run_id=?6",
            params![
                status_name,
                completed,
                error,
                sqlite_count(progress.entries_indexed),
                sqlite_count(progress.directories_visited),
                run_id
            ],
        )
        .map_err(|error| format!("Could not finalize index run: {error}"))?;
    if status == RunStatus::Complete {
        transaction
            .execute(
                "UPDATE entries SET present=0 WHERE volume_id=(
                    SELECT volume_id FROM index_runs WHERE run_id=?1
                ) AND (last_seen_run IS NULL OR last_seen_run<>?1)",
                [run_id],
            )
            .map_err(|error| format!("Could not reconcile stale index entries: {error}"))?;
        transaction
            .execute(
                "DELETE FROM excluded_directories WHERE volume_id=(
                    SELECT volume_id FROM index_runs WHERE run_id=?1
                ) AND (last_seen_run IS NULL OR last_seen_run<>?1)",
                [run_id],
            )
            .map_err(|error| {
                format!("Could not reconcile excluded directory identities: {error}")
            })?;
    }
    transaction
        .execute(
            "UPDATE universal_volumes SET last_index_status=?1,last_error=COALESCE(?2,last_error),
                last_index_completed_unix=CASE WHEN ?1='complete' THEN ?3 ELSE last_index_completed_unix END,
                last_sync_unix=CASE WHEN ?1='complete' THEN ?3 ELSE last_sync_unix END
             WHERE volume_id=(SELECT volume_id FROM index_runs WHERE run_id=?4)",
            params![status_name, error, epoch(), run_id],
        )
        .map_err(|error| format!("Could not update volume index state: {error}"))?;
    transaction
        .commit()
        .map_err(|error| format!("Could not commit index completion: {error}"))
}

fn record_issue(
    connection: &Connection,
    run_id: i64,
    relative_path: &str,
    kind: &str,
    message: &str,
) -> Result<(), String> {
    connection
        .execute(
            "INSERT INTO index_issues(run_id,relative_path,kind,message,recorded_unix)
             VALUES(?1,?2,?3,?4,?5)",
            params![run_id, relative_path, kind, message, epoch()],
        )
        .map_err(|error| format!("Could not record indexing issue: {error}"))?;
    Ok(())
}

fn make_entry_record(
    root: &Path,
    path: &Path,
    metadata: &fs::Metadata,
    is_directory: bool,
    parent_reference: Option<String>,
    file_reference: Option<String>,
) -> EntryRecord {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    EntryRecord {
        relative_path: relative_to_root(root, path),
        full_path: path.to_string_lossy().into_owned(),
        name,
        extension: (!is_directory)
            .then(|| {
                path.extension()
                    .map(|extension| extension.to_string_lossy().into_owned())
            })
            .flatten(),
        size: (!is_directory).then_some(metadata.len().min(i64::MAX as u64) as i64),
        created_unix: metadata.created().ok().and_then(system_time_to_epoch),
        modified_unix: metadata.modified().ok().and_then(system_time_to_epoch),
        accessed_unix: metadata.accessed().ok().and_then(system_time_to_epoch),
        is_directory,
        attributes: file_attributes(metadata),
        file_reference,
        parent_reference,
    }
}

fn system_time_to_epoch(time: SystemTime) -> Option<i64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
}

fn epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

fn relative_to_root(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('/', "\\")
}

fn excluded_directory(path: &Path, app_local_data: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if [
        "$Recycle.Bin",
        "RECYCLER",
        "System Volume Information",
        ".filemind",
    ]
    .iter()
    .any(|excluded| name.eq_ignore_ascii_case(excluded))
    {
        return true;
    }
    path_is_within(path, app_local_data)
}

fn path_is_within(path: &Path, base: &Path) -> bool {
    let path = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let base = base
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase();
    path == base || path.starts_with(&format!("{base}\\"))
}

fn volume_identity(volume_guid: &str, serial_number: Option<u32>) -> String {
    let normalized_guid = volume_guid
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();
    match serial_number {
        Some(serial) => format!("{normalized_guid}|{serial:08x}"),
        None => normalized_guid,
    }
}

#[cfg(windows)]
fn file_attributes(metadata: &fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes()
}

#[cfg(not(windows))]
fn file_attributes(_metadata: &fs::Metadata) -> u32 {
    0
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    file_attributes(metadata) & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(not(windows))]
fn discover_platform_volumes() -> Result<Vec<DiscoveredVolume>, String> {
    Err("Universal filesystem indexing is available only in the Windows desktop build.".into())
}

#[cfg(windows)]
fn discover_platform_volumes() -> Result<Vec<DiscoveredVolume>, String> {
    use windows_sys::Win32::{
        Foundation::{GetLastError, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{FindFirstVolumeW, FindNextVolumeW, FindVolumeClose},
    };

    let mut buffer = vec![0u16; 1024];
    let handle = unsafe { FindFirstVolumeW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(format!(
            "Windows could not enumerate volume GUIDs: {}",
            std::io::Error::last_os_error()
        ));
    }

    let result = (|| {
        let mut volumes = Vec::new();
        loop {
            let volume_guid = String::from_utf16_lossy(&buffer)
                .trim_end_matches('\0')
                .to_string();
            volumes.push(describe_volume(&volume_guid));
            if unsafe { FindNextVolumeW(handle, buffer.as_mut_ptr(), buffer.len() as u32) } == 0 {
                let error = unsafe { GetLastError() };
                if error != windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES {
                    return Err(format!(
                        "Windows could not continue volume enumeration (error {error})."
                    ));
                }
                break;
            }
        }
        Ok(volumes)
    })();
    unsafe {
        FindVolumeClose(handle);
    }

    let mut volumes = result?;
    volumes.retain(|volume| volume.volume_type == "fixed" || volume.volume_type == "removable");
    Ok(volumes)
}

#[cfg(windows)]
fn describe_volume(volume_guid: &str) -> DiscoveredVolume {
    use windows_sys::Win32::{
        Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW},
        System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE},
    };

    let mount_points = volume_mount_points(volume_guid);
    let root_path = mount_points
        .iter()
        .find(|path| path.as_bytes().get(1) == Some(&b':'))
        .or_else(|| mount_points.first())
        .cloned()
        .unwrap_or_else(|| volume_guid.to_string());
    let root_wide = wide(&root_path);
    let drive_type = unsafe { GetDriveTypeW(root_wide.as_ptr()) };
    let volume_type = match drive_type {
        DRIVE_FIXED => "fixed",
        DRIVE_REMOVABLE => "removable",
        _ => "other",
    }
    .to_string();

    let mut label = [0u16; 261];
    let mut file_system = [0u16; 64];
    let mut serial = 0u32;
    let info_available = unsafe {
        GetVolumeInformationW(
            wide(volume_guid).as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            file_system.as_mut_ptr(),
            file_system.len() as u32,
        )
    } != 0;
    let label = String::from_utf16_lossy(&label)
        .trim_end_matches('\0')
        .to_string();
    let file_system = info_available.then(|| {
        String::from_utf16_lossy(&file_system)
            .trim_end_matches('\0')
            .to_string()
    });
    let root = PathBuf::from(&root_path);
    let access_error = fs::read_dir(&root)
        .err()
        .map(|error| format!("Could not access volume root {}: {error}", root.display()));
    let serial_number = info_available.then_some(serial);
    let available = access_error.is_none();
    let error = access_error
        .or_else(|| (!info_available).then(|| "Windows could not read volume information.".into()));
    let volume_guid = volume_guid.trim_end_matches('\\').to_ascii_lowercase();
    DiscoveredVolume {
        id: volume_identity(&volume_guid, serial_number),
        volume_guid,
        serial_number,
        label,
        file_system,
        volume_type,
        root_path: root,
        mount_points,
        available,
        error,
    }
}

#[cfg(windows)]
fn volume_mount_points(volume_guid: &str) -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNamesForVolumeNameW;

    let volume = wide(volume_guid);
    let mut size = 512usize;
    loop {
        let mut paths = vec![0u16; size];
        let mut required = 0u32;
        let result = unsafe {
            GetVolumePathNamesForVolumeNameW(
                volume.as_ptr(),
                paths.as_mut_ptr(),
                paths.len() as u32,
                &mut required,
            )
        };
        if result != 0 {
            return paths
                .split(|unit| *unit == 0)
                .take_while(|part| !part.is_empty())
                .map(String::from_utf16_lossy)
                .collect();
        }
        if required as usize <= size {
            return Vec::new();
        }
        size = required as usize;
    }
}

#[cfg(windows)]
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_directory(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("filemind-universal-{name}-{unique}"));
        fs::create_dir_all(&path).expect("create test directory");
        path
    }

    fn test_volume(root: &Path) -> DiscoveredVolume {
        DiscoveredVolume {
            id: volume_identity(r"\\?\Volume{test}\", Some(42)),
            volume_guid: r"\\?\Volume{test}\".into(),
            serial_number: Some(42),
            label: "test".into(),
            file_system: Some("NTFS".into()),
            volume_type: "fixed".into(),
            root_path: root.to_path_buf(),
            mount_points: vec![root.to_string_lossy().into_owned()],
            available: true,
            error: None,
        }
    }

    #[cfg(windows)]
    fn set_test_root_reference(connection: &Connection, volume: &DiscoveredVolume) -> u64 {
        let reference =
            usn::file_reference(&volume.root_path).expect("read test volume root file identity");
        connection
            .execute(
                "UPDATE universal_volumes SET root_file_reference=?1 WHERE volume_id=?2",
                params![reference.to_string(), volume.id],
            )
            .expect("store test volume root identity");
        reference
    }

    fn test_event(
        file_reference: u64,
        parent_reference: u64,
        usn: i64,
        reason: u32,
        attributes: u32,
        name: &str,
    ) -> usn::UsnEvent {
        usn::UsnEvent {
            file_reference,
            parent_reference,
            usn,
            reason,
            attributes,
            name: name.into(),
        }
    }

    #[test]
    fn migrations_create_catalog_and_reject_newer_versions() {
        let root = temporary_directory("schema");
        let path = root.join("catalog.sqlite3");
        let connection = open_catalog_path(&path).expect("initialize catalog");
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("read schema version");
        assert_eq!(version, SCHEMA_VERSION);
        drop(connection);
        open_catalog_path(&path).expect("reopen migrated catalog");

        let connection = Connection::open(&path).expect("open catalog");
        connection
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .expect("set future schema version");
        assert!(open_catalog_path(&path).unwrap_err().contains("newer"));
        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn migration_from_v1_adds_journal_and_file_identity_state() {
        let root = temporary_directory("v1-migration");
        let path = root.join("catalog.sqlite3");
        let connection = Connection::open(&path).expect("create version-one catalog");
        connection
            .execute_batch(
                "CREATE TABLE universal_volumes (
                    volume_id TEXT PRIMARY KEY,volume_guid TEXT NOT NULL,
                    serial_number INTEGER,label TEXT NOT NULL,file_system TEXT,
                    volume_type TEXT NOT NULL,root_path TEXT NOT NULL,
                    mount_points_json TEXT NOT NULL,available INTEGER NOT NULL,
                    last_seen_unix INTEGER NOT NULL,last_index_started_unix INTEGER,
                    last_index_completed_unix INTEGER,last_index_status TEXT,last_error TEXT
                 );
                 CREATE TABLE index_runs (
                    run_id INTEGER PRIMARY KEY,volume_id TEXT NOT NULL,
                    started_unix INTEGER NOT NULL,completed_unix INTEGER,status TEXT NOT NULL,
                    entries_indexed INTEGER NOT NULL DEFAULT 0,
                    directories_visited INTEGER NOT NULL DEFAULT 0,error TEXT
                 );
                 CREATE TABLE entries (
                    entry_id INTEGER PRIMARY KEY,volume_id TEXT NOT NULL,
                    relative_path TEXT NOT NULL,full_path TEXT NOT NULL,name TEXT NOT NULL,
                    extension TEXT,size INTEGER,created_unix INTEGER,modified_unix INTEGER,
                    accessed_unix INTEGER,is_directory INTEGER NOT NULL,
                    attributes INTEGER NOT NULL,indexed_unix INTEGER NOT NULL,
                    present INTEGER NOT NULL DEFAULT 1,last_seen_run INTEGER,
                    UNIQUE(volume_id,relative_path)
                 );
                 PRAGMA user_version=1;",
            )
            .expect("create version-one schema");
        drop(connection);

        let connection = open_catalog_path(&path).expect("migrate version-one catalog");
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("read migrated schema version");
        assert_eq!(version, SCHEMA_VERSION);
        let has_file_reference: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('entries')
                 WHERE name='file_reference')",
                [],
                |row| row.get(0),
            )
            .expect("check file identity migration");
        let has_checkpoint: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('universal_volumes')
                 WHERE name='usn_checkpoint')",
                [],
                |row| row.get(0),
            )
            .expect("check checkpoint migration");
        assert!(has_file_reference);
        assert!(has_checkpoint);

        drop(connection);
        fs::remove_dir_all(root).expect("remove migration test directory");
    }

    #[test]
    fn migration_from_v2_adds_excluded_directory_tracking() {
        let root = temporary_directory("v2-migration");
        let path = root.join("catalog.sqlite3");
        let connection = open_catalog_path(&path).expect("create current catalog");
        connection
            .execute_batch("DROP TABLE excluded_directories; PRAGMA user_version=2;")
            .expect("simulate version-two catalog");
        drop(connection);

        let connection = open_catalog_path(&path).expect("migrate version-two catalog");
        let has_excluded_directories: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                 WHERE type='table' AND name='excluded_directories')",
                [],
                |row| row.get(0),
            )
            .expect("check excluded directory migration");
        assert!(has_excluded_directories);
        drop(connection);
        fs::remove_dir_all(root).expect("remove migration test directory");
    }

    #[test]
    fn events_inside_excluded_directories_remain_unindexed_and_track_new_boundaries() {
        let root = temporary_directory("excluded-usn-events");
        let private_data = temporary_directory("excluded-usn-private");
        let volume_root = root.join("volume");
        fs::create_dir(&volume_root).expect("create test volume");
        let mut connection =
            open_catalog_path(&root.join("catalog.sqlite3")).expect("open test catalog");
        let volume = test_volume(&volume_root);
        refresh_volumes(&mut connection, std::slice::from_ref(&volume)).expect("store test volume");
        let excluded_path = volume_root.join("junction");
        register_excluded_directory(&connection, &volume, &excluded_path, "22", None)
            .expect("register excluded directory");

        let child_directory = test_event(
            33,
            22,
            10,
            USN_REASON_FILE_CREATE,
            FILE_ATTRIBUTE_DIRECTORY,
            "nested",
        );
        commit_usn_batch(
            &connection,
            &volume,
            &private_data,
            &usn::UsnBatch {
                next_usn: 20,
                events: vec![child_directory],
            },
            0,
            7,
            None,
        )
        .expect("apply event beneath excluded directory");

        let (entry_count, tracked_path): (i64, String) = connection
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM entries WHERE volume_id=?1),
                    (SELECT full_path FROM excluded_directories
                     WHERE volume_id=?1 AND file_reference='33')",
                [&volume.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("inspect excluded directory event");
        assert_eq!(entry_count, 0);
        assert_eq!(PathBuf::from(tracked_path), excluded_path.join("nested"));

        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
        fs::remove_dir_all(private_data).expect("remove private test directory");
    }

    #[cfg(windows)]
    #[test]
    fn usn_create_modify_delete_and_checkpoint_are_committed_together() {
        let root = temporary_directory("usn-create-delete");
        let private_data = temporary_directory("usn-private");
        let volume_root = root.join("volume");
        fs::create_dir(&volume_root).expect("create test volume");
        let mut connection =
            open_catalog_path(&root.join("catalog.sqlite3")).expect("open test catalog");
        let volume = test_volume(&volume_root);
        refresh_volumes(&mut connection, std::slice::from_ref(&volume)).expect("store test volume");
        let root_reference = set_test_root_reference(&connection, &volume);
        let file_path = volume_root.join("created.txt");
        fs::write(&file_path, b"a").expect("create indexed test file");
        let file_reference = usn::file_reference(&file_path).expect("read test file identity");

        let create = usn::UsnBatch {
            next_usn: 20,
            events: vec![test_event(
                file_reference,
                root_reference,
                10,
                USN_REASON_FILE_CREATE,
                0,
                "created.txt",
            )],
        };
        commit_usn_batch(&connection, &volume, &private_data, &create, 0, 17, None)
            .expect("apply create event");

        fs::write(&file_path, b"updated").expect("modify indexed test file");
        let modify = usn::UsnBatch {
            next_usn: 30,
            events: vec![test_event(
                file_reference,
                root_reference,
                25,
                USN_REASON_DATA_OVERWRITE,
                0,
                "created.txt",
            )],
        };
        commit_usn_batch(&connection, &volume, &private_data, &modify, 20, 17, None)
            .expect("apply modify event");
        let size: i64 = connection
            .query_row(
                "SELECT size FROM entries WHERE volume_id=?1 AND name='created.txt'",
                [&volume.id],
                |row| row.get(0),
            )
            .expect("read updated file size");
        assert_eq!(size, 7);

        fs::remove_file(&file_path).expect("delete indexed test file");
        let delete = usn::UsnBatch {
            next_usn: 40,
            events: vec![test_event(
                file_reference,
                root_reference,
                35,
                USN_REASON_FILE_DELETE,
                0,
                "created.txt",
            )],
        };
        commit_usn_batch(&connection, &volume, &private_data, &delete, 30, 17, None)
            .expect("apply delete event");
        let (present, checkpoint): (bool, i64) = connection
            .query_row(
                "SELECT e.present,v.usn_checkpoint FROM entries e
                 JOIN universal_volumes v ON v.volume_id=e.volume_id
                 WHERE e.volume_id=?1 AND e.name='created.txt'",
                [&volume.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read deleted file and checkpoint");
        assert!(!present);
        assert_eq!(checkpoint, 40);

        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
        fs::remove_dir_all(private_data).expect("remove private test directory");
    }

    #[cfg(windows)]
    #[test]
    fn rename_pair_survives_batch_boundary_and_database_reopen() {
        let root = temporary_directory("usn-rename");
        let private_data = temporary_directory("usn-rename-private");
        let volume_root = root.join("volume");
        fs::create_dir(&volume_root).expect("create test volume");
        let catalog_path = root.join("catalog.sqlite3");
        let mut connection = open_catalog_path(&catalog_path).expect("open test catalog");
        let volume = test_volume(&volume_root);
        refresh_volumes(&mut connection, std::slice::from_ref(&volume)).expect("store test volume");
        let root_reference = set_test_root_reference(&connection, &volume);
        let old_path = volume_root.join("before.txt");
        let new_path = volume_root.join("after.txt");
        fs::write(&old_path, b"rename").expect("create original file");
        let file_reference = usn::file_reference(&old_path).expect("read file identity");

        commit_usn_batch(
            &connection,
            &volume,
            &private_data,
            &usn::UsnBatch {
                next_usn: 20,
                events: vec![test_event(
                    file_reference,
                    root_reference,
                    10,
                    USN_REASON_FILE_CREATE,
                    0,
                    "before.txt",
                )],
            },
            0,
            23,
            None,
        )
        .expect("index original file");
        fs::rename(&old_path, &new_path).expect("rename test file");

        commit_usn_batch(
            &connection,
            &volume,
            &private_data,
            &usn::UsnBatch {
                next_usn: 25,
                events: vec![test_event(
                    file_reference,
                    root_reference,
                    24,
                    USN_REASON_RENAME_OLD_NAME,
                    0,
                    "before.txt",
                )],
            },
            20,
            23,
            None,
        )
        .expect("persist rename-old event");
        drop(connection);

        let connection = open_catalog_path(&catalog_path).expect("reopen test catalog");
        commit_usn_batch(
            &connection,
            &volume,
            &private_data,
            &usn::UsnBatch {
                next_usn: 30,
                events: vec![test_event(
                    file_reference,
                    root_reference,
                    28,
                    USN_REASON_RENAME_NEW_NAME,
                    0,
                    "after.txt",
                )],
            },
            25,
            23,
            None,
        )
        .expect("pair rename-new event after reopening");

        let (old_count, new_count, pending_count): (i64, i64, i64) = connection
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM entries WHERE volume_id=?1 AND relative_path='before.txt'),
                    (SELECT COUNT(*) FROM entries WHERE volume_id=?1 AND relative_path='after.txt' AND present=1),
                    (SELECT COUNT(*) FROM pending_renames WHERE volume_id=?1)",
                [&volume.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("inspect rename result");
        assert_eq!(old_count, 0);
        assert_eq!(new_count, 1);
        assert_eq!(pending_count, 0);

        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
        fs::remove_dir_all(private_data).expect("remove private test directory");
    }

    #[cfg(windows)]
    #[test]
    fn directory_rename_updates_descendant_paths() {
        let root = temporary_directory("usn-directory-move");
        let private_data = temporary_directory("usn-directory-private");
        let volume_root = root.join("volume");
        fs::create_dir(&volume_root).expect("create test volume");
        let mut connection =
            open_catalog_path(&root.join("catalog.sqlite3")).expect("open test catalog");
        let volume = test_volume(&volume_root);
        refresh_volumes(&mut connection, std::slice::from_ref(&volume)).expect("store test volume");
        let root_reference = set_test_root_reference(&connection, &volume);
        let old_dir = volume_root.join("old");
        let new_dir = volume_root.join("new");
        fs::create_dir(&old_dir).expect("create original directory");
        let directory_reference = usn::file_reference(&old_dir).expect("read directory identity");
        let child_path = old_dir.join("child.txt");
        fs::write(&child_path, b"child").expect("create directory child");
        let child_reference = usn::file_reference(&child_path).expect("read child identity");

        commit_usn_batch(
            &connection,
            &volume,
            &private_data,
            &usn::UsnBatch {
                next_usn: 20,
                events: vec![
                    test_event(
                        directory_reference,
                        root_reference,
                        10,
                        USN_REASON_FILE_CREATE,
                        FILE_ATTRIBUTE_DIRECTORY,
                        "old",
                    ),
                    test_event(
                        child_reference,
                        directory_reference,
                        15,
                        USN_REASON_FILE_CREATE,
                        0,
                        "child.txt",
                    ),
                ],
            },
            0,
            29,
            None,
        )
        .expect("index directory and child");

        fs::rename(&old_dir, &new_dir).expect("move directory");
        commit_usn_batch(
            &connection,
            &volume,
            &private_data,
            &usn::UsnBatch {
                next_usn: 25,
                events: vec![test_event(
                    directory_reference,
                    root_reference,
                    24,
                    USN_REASON_RENAME_OLD_NAME,
                    FILE_ATTRIBUTE_DIRECTORY,
                    "old",
                )],
            },
            20,
            29,
            None,
        )
        .expect("persist directory rename-old event");
        commit_usn_batch(
            &connection,
            &volume,
            &private_data,
            &usn::UsnBatch {
                next_usn: 30,
                events: vec![test_event(
                    directory_reference,
                    root_reference,
                    28,
                    USN_REASON_RENAME_NEW_NAME,
                    FILE_ATTRIBUTE_DIRECTORY,
                    "new",
                )],
            },
            25,
            29,
            None,
        )
        .expect("apply directory rename-new event");

        let child_full_path: String = connection
            .query_row(
                "SELECT full_path FROM entries
                 WHERE volume_id=?1 AND relative_path='new\\child.txt' AND present=1",
                [&volume.id],
                |row| row.get(0),
            )
            .expect("read moved descendant path");
        assert_eq!(PathBuf::from(child_full_path), new_dir.join("child.txt"));

        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
        fs::remove_dir_all(private_data).expect("remove private test directory");
    }

    #[cfg(windows)]
    #[test]
    fn failed_event_batch_rolls_back_entries_and_checkpoint() {
        let root = temporary_directory("usn-rollback");
        let private_data = temporary_directory("usn-rollback-private");
        let volume_root = root.join("volume");
        fs::create_dir(&volume_root).expect("create test volume");
        let mut connection =
            open_catalog_path(&root.join("catalog.sqlite3")).expect("open test catalog");
        let volume = test_volume(&volume_root);
        refresh_volumes(&mut connection, std::slice::from_ref(&volume)).expect("store test volume");
        let root_reference = set_test_root_reference(&connection, &volume);
        let file_path = volume_root.join("retry.txt");
        fs::write(&file_path, b"retry").expect("create test file");
        let file_reference = usn::file_reference(&file_path).expect("read file identity");
        let create = test_event(
            file_reference,
            root_reference,
            10,
            USN_REASON_FILE_CREATE,
            0,
            "retry.txt",
        );
        let unsupported = test_event(
            file_reference,
            root_reference,
            11,
            USN_REASON_HARD_LINK_CHANGE,
            0,
            "retry.txt",
        );
        assert!(
            commit_usn_batch(
                &connection,
                &volume,
                &private_data,
                &usn::UsnBatch {
                    next_usn: 20,
                    events: vec![create.clone(), unsupported],
                },
                0,
                31,
                None,
            )
            .is_err()
        );
        let (entry_count, checkpoint): (i64, Option<i64>) = connection
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM entries WHERE volume_id=?1),
                    usn_checkpoint
                 FROM universal_volumes WHERE volume_id=?1",
                [&volume.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("verify failed batch rollback");
        assert_eq!(entry_count, 0);
        assert_eq!(checkpoint, None);

        let batch = usn::UsnBatch {
            next_usn: 20,
            events: vec![create],
        };
        commit_usn_batch(&connection, &volume, &private_data, &batch, 0, 31, None)
            .expect("retry rolled-back batch");
        assert!(
            commit_usn_batch(&connection, &volume, &private_data, &batch, 0, 31, None,).is_err()
        );
        let entry_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE volume_id=?1 AND present=1",
                [&volume.id],
                |row| row.get(0),
            )
            .expect("verify idempotent committed entry");
        assert_eq!(entry_count, 1);

        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
        fs::remove_dir_all(private_data).expect("remove private test directory");
    }

    #[test]
    fn filename_and_full_path_prefix_queries_have_catalog_indexes() {
        let connection = Connection::open_in_memory().expect("open in-memory SQLite");
        let mut connection = connection;
        migrate_schema(&mut connection).expect("create catalog schema");

        let exact_name_plan: String = connection
            .query_row(
                "EXPLAIN QUERY PLAN
                 SELECT entry_id FROM entries
                 WHERE present=1 AND name=?1 COLLATE NOCASE LIMIT 100",
                ["report.pdf"],
                |row| row.get(3),
            )
            .expect("explain exact filename lookup");
        assert!(exact_name_plan.contains("entries_name_lookup_idx"));

        let prefix_name_plan: String = connection
            .query_row(
                "EXPLAIN QUERY PLAN
                 SELECT entry_id FROM entries
                 WHERE present=1 AND name LIKE 'report%' COLLATE NOCASE LIMIT 100",
                [],
                |row| row.get(3),
            )
            .expect("explain filename prefix lookup");
        assert!(prefix_name_plan.contains("entries_name_lookup_idx"));

        let path_prefix_plan: String = connection
            .query_row(
                r"EXPLAIN QUERY PLAN
                  SELECT entry_id FROM entries
                  WHERE present=1 AND full_path LIKE 'C:\Users\%' COLLATE NOCASE LIMIT 100",
                [],
                |row| row.get(3),
            )
            .expect("explain full-path prefix lookup");
        assert!(path_prefix_plan.contains("entries_path_lookup_idx"));
    }

    #[test]
    fn volume_identity_ignores_mount_points_and_includes_serial() {
        let first = volume_identity(r"\\?\Volume{ABC}\", Some(0x1234));
        let same_volume = volume_identity(r"\\?\VOLUME{abc}", Some(0x1234));
        let reformatted = volume_identity(r"\\?\Volume{ABC}\", Some(0x5678));
        assert_eq!(first, same_volume);
        assert_ne!(first, reformatted);
    }

    #[test]
    fn journal_reset_restarts_full_scan_without_dropping_last_checkpoint() {
        let root = temporary_directory("journal-reset");
        let volume_root = root.join("volume");
        fs::create_dir(&volume_root).expect("create test volume");
        let mut connection =
            open_catalog_path(&root.join("catalog.sqlite3")).expect("open test catalog");
        let volume = test_volume(&volume_root);
        refresh_volumes(&mut connection, std::slice::from_ref(&volume)).expect("store test volume");
        connection
            .execute(
                "INSERT INTO index_runs(
                    volume_id,started_unix,status,usn_journal_id,usn_baseline_usn
                 ) VALUES(?1,?2,'cancelled','7',90)",
                params![volume.id, epoch()],
            )
            .expect("create interrupted journal-based run");
        let run_id = connection.last_insert_rowid();
        connection
            .execute(
                "INSERT INTO index_queue(run_id,relative_path,status)
                 VALUES(?1,'','done')",
                [run_id],
            )
            .expect("mark root as previously completed");
        connection
            .execute(
                "INSERT INTO pending_renames(
                    volume_id,file_reference,old_parent_reference,old_name,old_usn
                 ) VALUES(?1,'22','1','old.txt',95)",
                [&volume.id],
            )
            .expect("persist incomplete rename");
        connection
            .execute(
                "UPDATE universal_volumes SET usn_journal_id='7',usn_checkpoint=95,
                    sync_status='interrupted' WHERE volume_id=?1",
                [&volume.id],
            )
            .expect("persist old journal checkpoint");

        let current = usn::JournalInfo {
            journal_id: 8,
            first_usn: 10,
            next_usn: 100,
        };
        let (resumed_run, baseline) = prepare_run(&connection, &volume.id, Some(&current))
            .expect("restart full index after journal reset");
        assert_eq!(resumed_run, run_id);
        assert_eq!(
            baseline,
            Some(JournalCheckpoint {
                journal_id: 8,
                usn: 100
            })
        );
        let (checkpoint, status, pending, queue_status): (Option<i64>, String, i64, String) =
            connection
                .query_row(
                    "SELECT v.usn_checkpoint,v.sync_status,
                    (SELECT COUNT(*) FROM pending_renames WHERE volume_id=v.volume_id),
                    (SELECT status FROM index_queue WHERE run_id=?2)
                 FROM universal_volumes v WHERE v.volume_id=?1",
                    params![volume.id, run_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .expect("read reset recovery state");
        assert_eq!(checkpoint, Some(95));
        assert_eq!(status, "full_scan");
        assert_eq!(pending, 1);
        assert_eq!(queue_status, "pending");

        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[cfg(windows)]
    #[test]
    fn windows_discovery_returns_unique_volume_guid_identities() {
        let volumes = discover_platform_volumes().expect("enumerate Windows volumes");
        assert!(!volumes.is_empty());
        let identities: std::collections::HashSet<_> =
            volumes.iter().map(|volume| volume.id.as_str()).collect();
        assert_eq!(identities.len(), volumes.len());
        for volume in volumes {
            assert!(
                volume
                    .volume_guid
                    .starts_with(&r"\\?\Volume{".to_ascii_lowercase())
            );
            assert_eq!(
                volume.id,
                volume_identity(&volume.volume_guid, volume.serial_number)
            );
            assert!(volume.volume_type == "fixed" || volume.volume_type == "removable");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "read-only diagnostic; requires access to an active NTFS USN Journal"]
    fn reads_current_native_ntfs_journal_without_modifying_it() {
        let volumes = discover_platform_volumes().expect("enumerate Windows volumes");
        let mut last_error = None;
        let mut result = None;
        for volume in volumes.iter().filter(|volume| {
            volume.available
                && volume
                    .file_system
                    .as_deref()
                    .is_some_and(|file_system| file_system.eq_ignore_ascii_case("NTFS"))
        }) {
            match usn::query_journal(&volume.volume_guid) {
                Ok(journal) => {
                    result = Some((volume, journal));
                    break;
                }
                Err(error) => last_error = Some(error.to_string()),
            }
        }
        let (volume, journal) = result.unwrap_or_else(|| {
            panic!(
                "No accessible active NTFS journal was found: {}",
                last_error.unwrap_or_else(|| "no NTFS volume discovered".into())
            )
        });
        let bytes =
            usn::read_journal_batch(&volume.volume_guid, journal.next_usn, journal.journal_id)
                .expect("read current journal boundary");
        let batch = usn::decode_batch(&bytes).expect("decode native journal response");
        assert!(batch.next_usn >= journal.next_usn);
        assert!(
            batch
                .events
                .iter()
                .all(|event| event.usn >= journal.next_usn)
        );
    }

    #[test]
    fn bundled_sqlite_supports_fts5_trigram() {
        let connection = Connection::open_in_memory().expect("open in-memory SQLite");
        connection
            .execute_batch(
                "CREATE VIRTUAL TABLE trigram_probe USING fts5(value, tokenize='trigram');",
            )
            .expect("bundled SQLite should expose the FTS5 trigram tokenizer");
    }

    #[test]
    fn partial_runs_and_disconnected_volumes_preserve_indexed_records() {
        let root = temporary_directory("partial");
        let private_data = temporary_directory("partial-private");
        let volume_root = root.join("volume");
        fs::create_dir(&volume_root).expect("create volume root");
        let file_path = volume_root.join("keep.txt");
        fs::write(&file_path, b"metadata only").expect("create indexed file");

        let mut connection =
            open_catalog_path(&root.join("index.sqlite3")).expect("initialize index catalog");
        let volume = test_volume(&volume_root);
        refresh_volumes(&mut connection, std::slice::from_ref(&volume)).expect("store test volume");
        let status = index_volume(
            &mut connection,
            &volume,
            &private_data,
            &AtomicBool::new(false),
            |_| Ok(()),
        )
        .expect("complete initial index");
        assert_eq!(status, RunStatus::Complete);

        fs::remove_file(file_path).expect("remove indexed file");
        let (run_id, _) = prepare_run(&connection, &volume.id, None).expect("start follow-up run");
        finish_run(
            &connection,
            run_id,
            RunStatus::Partial,
            &UniversalIndexProgress::default(),
            Some("simulated inaccessible directory"),
        )
        .expect("finalize partial run");
        connection
            .execute(
                "UPDATE universal_volumes SET usn_journal_id='7',usn_checkpoint=42,
                    sync_status='journal_ready' WHERE volume_id=?1",
                [&volume.id],
            )
            .expect("store last successful checkpoint");
        refresh_volumes(&mut connection, &[]).expect("mark volume disconnected");

        let (present, available, checkpoint): (bool, bool, Option<i64>) = connection
            .query_row(
                "SELECT e.present,v.available,v.usn_checkpoint FROM entries e
                 JOIN universal_volumes v ON v.volume_id=e.volume_id
                 WHERE e.volume_id=?1 AND e.name='keep.txt'",
                [&volume.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read retained index record");
        assert!(present);
        assert!(!available);
        assert_eq!(checkpoint, Some(42));

        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
        fs::remove_dir_all(private_data).expect("remove private test directory");
    }

    #[test]
    fn indexing_commits_metadata_and_resumes_after_cancellation() {
        let root = temporary_directory("resume");
        let private_data = temporary_directory("private");
        let catalog_path = root.join("index.sqlite3");
        let volume_root = root.join("volume");
        fs::create_dir(&volume_root).expect("create volume root");
        let files_dir = volume_root.join("files");
        fs::create_dir(&files_dir).expect("create indexed directory");
        for index in 0..600 {
            fs::write(
                files_dir.join(format!("item-{index:04}.txt")),
                b"metadata only",
            )
            .expect("create indexed file");
        }
        fs::create_dir(volume_root.join("$Recycle.Bin")).expect("create recycle bin");
        fs::write(
            volume_root.join("$Recycle.Bin").join("ignored.txt"),
            b"ignored",
        )
        .expect("create excluded file");
        fs::create_dir(volume_root.join(".filemind")).expect("create private directory");
        fs::write(
            volume_root.join(".filemind").join("ignored.txt"),
            b"ignored",
        )
        .expect("create private file");

        let mut connection = open_catalog_path(&catalog_path).expect("initialize index catalog");
        let volume = test_volume(&volume_root);
        refresh_volumes(&mut connection, std::slice::from_ref(&volume)).expect("store test volume");
        let cancel = AtomicBool::new(false);
        let mut cancelled_after_batch = false;
        let status = index_volume(
            &mut connection,
            &volume,
            &private_data,
            &cancel,
            |progress| {
                if progress.entries_indexed >= WRITE_BATCH_SIZE as u64 && !cancelled_after_batch {
                    cancelled_after_batch = true;
                    cancel.store(true, Ordering::Release);
                }
                Ok(())
            },
        )
        .expect("cancel first indexing run");
        assert_eq!(status, RunStatus::Cancelled);
        let committed: i64 = connection
            .query_row("SELECT COUNT(*) FROM entries WHERE present=1", [], |row| {
                row.get(0)
            })
            .expect("count committed entries");
        assert_eq!(committed, WRITE_BATCH_SIZE as i64 + 1);

        cancel.store(false, Ordering::Release);
        connection
            .execute(
                "UPDATE index_queue SET status='done' WHERE run_id=(
                    SELECT run_id FROM index_runs WHERE volume_id=?1
                )",
                [&volume.id],
            )
            .expect("simulate completed directories before interruption");
        fs::write(
            files_dir.join("item-added-while-stopped.txt"),
            b"new metadata",
        )
        .expect("add file while indexing is stopped");
        let status = index_volume(&mut connection, &volume, &private_data, &cancel, |_| Ok(()))
            .expect("resume indexing run");
        assert_eq!(status, RunStatus::Complete);
        let (sync_status, sync_error): (String, Option<String>) = connection
            .query_row(
                "SELECT sync_status,last_error FROM universal_volumes WHERE volume_id=?1",
                [&volume.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read fallback synchronization status");
        assert_eq!(sync_status, "full_scan_only");
        assert!(sync_error.is_some());
        let indexed_files: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE volume_id=?1 AND present=1 AND is_directory=0",
                [&volume.id],
                |row| row.get(0),
            )
            .expect("count indexed files");
        assert_eq!(indexed_files, 601);
        let ignored: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE name='ignored.txt'",
                [],
                |row| row.get(0),
            )
            .expect("count excluded files");
        assert_eq!(ignored, 0);

        drop(connection);
        fs::remove_dir_all(root).expect("remove test directory");
        fs::remove_dir_all(private_data).expect("remove private test directory");
    }
}
