use serde::Serialize;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesystemLocation {
    id: String,
    name: String,
    path: Option<String>,
    location_type: String,
    available: bool,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryBreadcrumb {
    name: String,
    path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryEntry {
    name: String,
    path: String,
    is_directory: bool,
    is_reparse_point: bool,
    is_hidden: bool,
    is_system: bool,
    extension: Option<String>,
    size: Option<u64>,
    modified_unix: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryIssue {
    path: String,
    message: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryListing {
    path: String,
    parent_path: Option<String>,
    breadcrumbs: Vec<DirectoryBreadcrumb>,
    entries: Vec<DirectoryEntry>,
    issues: Vec<DirectoryIssue>,
}

#[tauri::command]
pub fn get_filesystem_roots() -> Result<Vec<FilesystemLocation>, String> {
    #[cfg(windows)]
    {
        windows::filesystem_roots()
    }
    #[cfg(not(windows))]
    {
        Err("Universal filesystem browsing is available only in the Windows desktop build.".into())
    }
}

#[tauri::command]
pub fn get_known_folders() -> Result<Vec<FilesystemLocation>, String> {
    #[cfg(windows)]
    {
        windows::known_folders()
    }
    #[cfg(not(windows))]
    {
        Err("Windows known folders are available only in the Windows desktop build.".into())
    }
}

#[tauri::command]
pub fn list_directory(path: String, show_hidden_system: bool) -> Result<DirectoryListing, String> {
    let requested_path = PathBuf::from(&path);
    validate_directory(&requested_path)?;

    let entries =
        fs::read_dir(&requested_path).map_err(|error| access_error(&requested_path, error))?;
    let mut listing_entries = Vec::new();
    let mut issues = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(DirectoryIssue {
                    path: requested_path.to_string_lossy().into_owned(),
                    message: access_error(&requested_path, error),
                });
                continue;
            }
        };
        let entry_path = entry.path();
        let metadata = match fs::symlink_metadata(&entry_path) {
            Ok(metadata) => metadata,
            Err(error) => {
                issues.push(DirectoryIssue {
                    path: entry_path.to_string_lossy().into_owned(),
                    message: access_error(&entry_path, error),
                });
                continue;
            }
        };
        let is_reparse_point = is_link_or_reparse_point(&metadata);
        let (is_hidden, is_system) = hidden_system_attributes(&metadata);
        if !show_hidden_system && (is_hidden || is_system) {
            continue;
        }
        let is_directory = metadata.is_dir();
        let is_file = metadata.is_file() && !is_reparse_point;
        listing_entries.push(DirectoryEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry_path.to_string_lossy().into_owned(),
            is_directory,
            is_reparse_point,
            is_hidden,
            is_system,
            extension: if is_directory || is_reparse_point {
                None
            } else {
                entry_path
                    .extension()
                    .map(|extension| extension.to_string_lossy().into_owned())
            },
            size: is_file.then_some(metadata.len()),
            modified_unix: if is_reparse_point {
                None
            } else {
                metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs())
            },
        });
    }

    listing_entries.sort_by(|left, right| {
        right
            .is_directory
            .cmp(&left.is_directory)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });

    let parent_path = requested_path
        .parent()
        .filter(|parent| *parent != requested_path)
        .map(|parent| parent.to_string_lossy().into_owned());

    Ok(DirectoryListing {
        path: requested_path.to_string_lossy().into_owned(),
        parent_path,
        breadcrumbs: breadcrumbs(&requested_path),
        entries: listing_entries,
        issues,
    })
}

#[tauri::command]
pub fn open_file(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let requested_path = PathBuf::from(&path);
    validate_file(&requested_path)?;

    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_path(path.clone(), None::<&str>)
        .map_err(|error| {
            format!(
                "The system could not open {path} with its default application. Check its file association and access permissions: {error}"
            )
        })
}

fn validate_file(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("The requested file path must be absolute.".into());
    }
    validate_path_components(path)?;

    let metadata = fs::symlink_metadata(path).map_err(|error| access_error(path, error))?;
    if is_link_or_reparse_point(&metadata) {
        return Err(format!(
            "The requested file is a symbolic link or reparse point: {}",
            path.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "The requested path is not a regular file: {}",
            path.display()
        ));
    }
    Ok(())
}

fn validate_directory(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("The requested directory path must be absolute.".into());
    }
    validate_path_components(path)?;

    let metadata = fs::symlink_metadata(path).map_err(|error| access_error(path, error))?;
    if is_link_or_reparse_point(&metadata) {
        return Err(format!(
            "The requested directory is a symbolic link or reparse point: {}",
            path.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(format!(
            "The requested path is not a directory: {}",
            path.display()
        ));
    }
    Ok(())
}

fn validate_path_components(path: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => {
                current.push(component.as_os_str());
                validate_path_component(&current)?;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err("Parent-directory path segments are not allowed.".into());
            }
            Component::Normal(name) => {
                current.push(name);
                validate_path_component(&current)?;
            }
        }
    }
    Ok(())
}

fn validate_path_component(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| access_error(path, error))?;
    if is_link_or_reparse_point(&metadata) {
        return Err(format!(
            "The path contains a symbolic link or reparse point: {}",
            path.display()
        ));
    }
    Ok(())
}

fn breadcrumbs(path: &Path) -> Vec<DirectoryBreadcrumb> {
    let mut ancestors: Vec<_> = path.ancestors().collect();
    ancestors.reverse();
    ancestors
        .into_iter()
        .map(|ancestor| DirectoryBreadcrumb {
            name: ancestor
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| ancestor.to_string_lossy().into_owned()),
            path: ancestor.to_string_lossy().into_owned(),
        })
        .collect()
}

fn access_error(path: &Path, error: io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => format!("The path is no longer available: {}", path.display()),
        io::ErrorKind::PermissionDenied => {
            format!("Access was denied for: {}", path.display())
        }
        _ => format!("Could not access {}: {error}", path.display()),
    }
}

#[cfg(windows)]
fn hidden_system_attributes(metadata: &fs::Metadata) -> (bool, bool) {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};

    let attributes = metadata.file_attributes();
    (
        attributes & FILE_ATTRIBUTE_HIDDEN != 0,
        attributes & FILE_ATTRIBUTE_SYSTEM != 0,
    )
}

#[cfg(not(windows))]
fn hidden_system_attributes(_metadata: &fs::Metadata) -> (bool, bool) {
    (false, false)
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

#[cfg(windows)]
mod windows {
    use super::{FilesystemLocation, validate_directory};
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, ptr};
    use windows_sys::Win32::{
        Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW},
        System::Com::CoTaskMemFree,
        System::WindowsProgramming::{
            DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
        },
        UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
            FOLDERID_Pictures, FOLDERID_Videos, SHGetKnownFolderPath,
        },
    };

    pub(super) fn filesystem_roots() -> Result<Vec<FilesystemLocation>, String> {
        let drive_mask = unsafe { GetLogicalDrives() };
        if drive_mask == 0 {
            return Err(format!(
                "Windows could not enumerate filesystem roots: {}",
                std::io::Error::last_os_error()
            ));
        }

        let mut roots = Vec::new();
        for index in 0..26 {
            if drive_mask & (1 << index) == 0 {
                continue;
            }
            let letter = (b'A' + index as u8) as char;
            let path = format!("{letter}:\\");
            let wide_path = wide(&path);
            let drive_type = unsafe { GetDriveTypeW(wide_path.as_ptr()) };
            let location_type = match drive_type {
                DRIVE_REMOVABLE => "removable",
                DRIVE_FIXED => "fixed",
                DRIVE_REMOTE => "network",
                DRIVE_CDROM => "optical",
                DRIVE_RAMDISK => "ram",
                _ => "unknown",
            };
            let mut label = [0u16; 261];
            let label_result = unsafe {
                GetVolumeInformationW(
                    wide_path.as_ptr(),
                    label.as_mut_ptr(),
                    label.len() as u32,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                )
            };
            let volume_label = if label_result != 0 {
                String::from_utf16_lossy(&label)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string()
            } else {
                String::new()
            };
            let name = if volume_label.is_empty() {
                format!("{letter}:")
            } else {
                format!("{volume_label} ({letter}:)")
            };
            let access = validate_directory(&PathBuf::from(&path));
            roots.push(FilesystemLocation {
                id: format!("drive:{letter}"),
                name,
                path: Some(path),
                location_type: location_type.into(),
                available: access.is_ok(),
                error: access.err(),
            });
        }
        Ok(roots)
    }

    pub(super) fn known_folders() -> Result<Vec<FilesystemLocation>, String> {
        Ok(vec![
            known_folder("known:desktop", "Desktop", &FOLDERID_Desktop),
            known_folder("known:downloads", "Downloads", &FOLDERID_Downloads),
            known_folder("known:documents", "Documents", &FOLDERID_Documents),
            known_folder("known:music", "Music", &FOLDERID_Music),
            known_folder("known:pictures", "Pictures", &FOLDERID_Pictures),
            known_folder("known:videos", "Videos", &FOLDERID_Videos),
        ])
    }

    fn known_folder(
        id: &str,
        name: &str,
        folder_id: &windows_sys::core::GUID,
    ) -> FilesystemLocation {
        match known_folder_path(folder_id) {
            Ok(path) => {
                let path_string = path.to_string_lossy().into_owned();
                let access = validate_directory(&path);
                FilesystemLocation {
                    id: id.into(),
                    name: name.into(),
                    path: Some(path_string),
                    location_type: "known-folder".into(),
                    available: access.is_ok(),
                    error: access.err(),
                }
            }
            Err(error) => FilesystemLocation {
                id: id.into(),
                name: name.into(),
                path: None,
                location_type: "known-folder".into(),
                available: false,
                error: Some(error),
            },
        }
    }

    fn known_folder_path(folder_id: &windows_sys::core::GUID) -> Result<PathBuf, String> {
        let mut raw_path = ptr::null_mut();
        let result = unsafe { SHGetKnownFolderPath(folder_id, 0, ptr::null_mut(), &mut raw_path) };
        if result < 0 {
            if !raw_path.is_null() {
                unsafe { CoTaskMemFree(raw_path.cast()) };
            }
            return Err(format!(
                "Windows could not resolve the known folder (HRESULT {result:#x})."
            ));
        }
        if raw_path.is_null() {
            return Err("Windows returned an empty known-folder path.".into());
        }

        let mut length = 0;
        unsafe {
            while *raw_path.add(length) != 0 {
                length += 1;
            }
        }
        let path = unsafe {
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(
                raw_path, length,
            )))
        };
        unsafe { CoTaskMemFree(raw_path.cast()) };
        Ok(path)
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::list_directory;
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temporary_directory(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("filemind-browse-{name}-{unique}"));
        fs::create_dir_all(&path).expect("create temporary directory");
        path
    }

    #[test]
    fn lists_only_immediate_children_with_metadata() {
        let root = temporary_directory("listing");
        let child_directory = root.join("Folder");
        fs::create_dir(&child_directory).expect("create child directory");
        fs::write(child_directory.join("nested.txt"), b"nested").expect("create nested file");
        fs::write(root.join("note.txt"), b"hello").expect("create child file");

        let listing =
            list_directory(root.to_string_lossy().into_owned(), false).expect("list directory");
        assert_eq!(listing.entries.len(), 2);
        assert_eq!(listing.entries[0].name, "Folder");
        assert!(listing.entries[0].is_directory);
        assert_eq!(listing.entries[1].name, "note.txt");
        assert_eq!(listing.entries[1].extension.as_deref(), Some("txt"));
        assert_eq!(listing.entries[1].size, Some(5));
        assert_eq!(listing.entries[1].is_reparse_point, false);
        assert_eq!(
            listing.breadcrumbs.last().unwrap().path,
            root.to_string_lossy()
        );
        fs::remove_dir_all(root).expect("remove temporary directory");
    }

    #[test]
    fn rejects_parent_segments_and_missing_directories() {
        let root = temporary_directory("validation");
        let parent_segment = root.join("..").join("outside");
        let parent_error =
            match list_directory(parent_segment.to_string_lossy().into_owned(), false) {
                Err(error) => error,
                Ok(_) => panic!("parent traversal should fail"),
            };
        assert!(parent_error.contains("Parent-directory"));

        let missing = root.join("missing");
        let missing_error = match list_directory(missing.to_string_lossy().into_owned(), false) {
            Err(error) => error,
            Ok(_) => panic!("missing directory should fail"),
        };
        assert!(missing_error.contains("no longer available"));
        fs::remove_dir_all(root).expect("remove temporary directory");
    }

    #[test]
    fn validates_regular_files_without_restricting_extensions() {
        let root = temporary_directory("open-file");
        let file = root.join("document.unregistered-extension");
        fs::write(&file, b"unchanged").expect("create test file");

        assert!(super::validate_file(&file).is_ok());
        assert!(
            super::validate_file(&root)
                .unwrap_err()
                .contains("not a regular file")
        );
        assert!(
            super::validate_file(&root.join("missing.pdf"))
                .unwrap_err()
                .contains("no longer available")
        );
        assert!(
            super::validate_file(std::path::Path::new("relative.txt"))
                .unwrap_err()
                .contains("absolute")
        );
        assert!(
            super::validate_file(&root.join("..").join("outside.txt"))
                .unwrap_err()
                .contains("Parent-directory")
        );

        fs::remove_dir_all(root).expect("remove temporary directory");
    }

    #[cfg(windows)]
    #[test]
    fn lists_but_never_enters_directory_symlinks() {
        use std::os::windows::fs::symlink_dir;

        let root = temporary_directory("symlink");
        let target = root.join("target");
        let link = root.join("link");
        fs::create_dir(&target).expect("create link target");
        if let Err(error) = symlink_dir(&target, &link) {
            eprintln!(
                "Skipping symlink traversal test because Windows denied link creation: {error}"
            );
            fs::remove_dir_all(root).expect("remove temporary directory");
            return;
        }

        let listing =
            list_directory(root.to_string_lossy().into_owned(), false).expect("list directory");
        let link_entry = listing
            .entries
            .iter()
            .find(|entry| entry.name == "link")
            .expect("symlink appears in the listing");
        assert!(link_entry.is_reparse_point);
        assert!(
            super::validate_file(&link.join("linked-file.txt"))
                .unwrap_err()
                .contains("symbolic link or reparse point")
        );

        let link_error = match list_directory(link.to_string_lossy().into_owned(), false) {
            Err(error) => error,
            Ok(_) => panic!("directory symlinks must not be followed"),
        };
        assert!(link_error.contains("symbolic link or reparse point"));
        fs::remove_dir_all(root).expect("remove temporary directory");
    }

    #[cfg(windows)]
    #[test]
    fn hides_hidden_and_system_entries_until_requested() {
        use std::{os::windows::ffi::OsStrExt, path::Path};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
        };

        fn set_attributes(path: &Path, attributes: u32) {
            let wide_path = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect::<Vec<_>>();
            let result = unsafe { SetFileAttributesW(wide_path.as_ptr(), attributes) };
            assert_ne!(result, 0, "set attributes on {}", path.display());
        }

        let root = temporary_directory("visibility");
        let ordinary = root.join("desktop.ini");
        let hidden = root.join("hidden.txt");
        let system = root.join("system.txt");
        fs::write(&ordinary, b"ordinary name").expect("create ordinary file");
        fs::write(&hidden, b"hidden file").expect("create hidden file");
        fs::write(&system, b"system file").expect("create system file");
        set_attributes(&ordinary, FILE_ATTRIBUTE_NORMAL);
        set_attributes(&hidden, FILE_ATTRIBUTE_HIDDEN);
        set_attributes(&system, FILE_ATTRIBUTE_SYSTEM);

        let default_listing =
            list_directory(root.to_string_lossy().into_owned(), false).expect("list by default");
        assert_eq!(default_listing.entries.len(), 1);
        assert_eq!(default_listing.entries[0].name, "desktop.ini");
        assert!(!default_listing.entries[0].is_hidden);
        assert!(!default_listing.entries[0].is_system);

        let complete_listing =
            list_directory(root.to_string_lossy().into_owned(), true).expect("list all entries");
        assert_eq!(complete_listing.entries.len(), 3);
        let hidden_entry = complete_listing
            .entries
            .iter()
            .find(|entry| entry.name == "hidden.txt")
            .expect("hidden entry appears when enabled");
        let system_entry = complete_listing
            .entries
            .iter()
            .find(|entry| entry.name == "system.txt")
            .expect("system entry appears when enabled");
        assert!(hidden_entry.is_hidden);
        assert!(!hidden_entry.is_system);
        assert!(!system_entry.is_hidden);
        assert!(system_entry.is_system);

        set_attributes(&hidden, FILE_ATTRIBUTE_NORMAL);
        set_attributes(&system, FILE_ATTRIBUTE_NORMAL);
        fs::remove_dir_all(root).expect("remove temporary directory");
    }

    #[cfg(windows)]
    #[test]
    fn resolves_windows_drives_and_known_folder_locations() {
        let roots = super::get_filesystem_roots().expect("discover Windows drives");
        assert!(!roots.is_empty());
        assert!(roots.iter().all(|root| {
            root.path
                .as_ref()
                .map(|path| PathBuf::from(path).is_absolute())
                .unwrap_or(false)
        }));

        let folders = super::get_known_folders().expect("resolve known folders");
        assert_eq!(folders.len(), 6);
        for id in ["known:music", "known:pictures", "known:videos"] {
            assert!(folders.iter().any(|folder| folder.id == id));
        }
        for folder in folders.iter().filter(|folder| {
            ["known:music", "known:pictures", "known:videos"].contains(&folder.id.as_str())
        }) {
            if folder.available {
                list_directory(folder.path.clone().expect("available folder path"), false)
                    .expect("navigate into available media known folder");
            } else {
                assert!(folder.error.is_some());
            }
        }
    }
}
