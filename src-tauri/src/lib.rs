// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
mod browsing;
mod storage;
mod universal_index;

#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(storage::VaultService::default())
        .manage(universal_index::UniversalIndexService::default())
        .invoke_handler(tauri::generate_handler![
            greet,
            browsing::get_filesystem_roots,
            browsing::get_known_folders,
            browsing::list_directory,
            browsing::open_file,
            storage::get_vault_snapshot,
            storage::register_file_vault,
            storage::scan_file_vault,
            storage::cancel_file_vault_scan,
            storage::get_file_vault_scan_progress,
            storage::search_file_vault,
            storage::get_file_vault_eject_state,
            storage::prepare_file_vault_eject,
            storage::confirm_file_vault_eject,
            storage::cancel_file_vault_eject,
            universal_index::get_universal_index_volumes,
            universal_index::start_universal_indexing,
            universal_index::cancel_universal_indexing,
            universal_index::get_universal_index_progress
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
