//! Tauri v2 desktop application shell for OpenGMod Tools.

pub mod commands;
pub mod platform_win;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use opengmod_steam::{
    build_http_client, IpcServerHandle, NativeCdnBackend, SteamService, SteamVentAuthBackend,
    UnconfiguredServerBackend,
};
use tauri::Manager;

use crate::commands::UiAppConfig;
use crate::platform_win::{WinFileLinkOps, WinProcessLauncher, WinTokenStorage};

/// Metadata for a game process spawned by this launcher session.
pub struct TrackedGame {
    pub pid: u32,
    pub executable: String,
    pub started_at: String,
    pub started_instant: Instant,
    pub command_line: String,
}

/// Shared managed state injected into all Tauri command handlers.
pub struct AppState {
    pub config_path: PathBuf,
    pub config: Arc<RwLock<UiAppConfig>>,
    pub steam: Arc<SteamService>,
    pub ipc: Arc<tokio::sync::Mutex<Option<IpcServerHandle>>>,
    pub running_game: Arc<RwLock<Option<TrackedGame>>>,
    pub link_ops: Arc<WinFileLinkOps>,
    pub process_launcher: Arc<WinProcessLauncher>,
    pub profile_vdf_synced: Arc<RwLock<bool>>,
    pub qr_challenge_id: Arc<RwLock<Option<String>>>,
}

fn load_ui_config(path: &std::path::Path) -> UiAppConfig {
    if !path.is_file() {
        return UiAppConfig::default();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<UiAppConfig>(&s).ok())
        .unwrap_or_default()
}

/// Entry point invoked from `src-tauri/src/main.rs` and mobile/desktop targets.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let config_dir = app
                .path()
                .app_config_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("opengmod-tools"));
            let _ = std::fs::create_dir_all(&config_dir);
            let config_path = config_dir.join("config.json");
            let loaded_cfg = load_ui_config(&config_path);

            let http = build_http_client().expect("failed to build rustls HTTP client");
            let guard_store_path = config_dir.join("steam_guard.dat");
            let auth_backend =
                SteamVentAuthBackend::with_guard_store_path(http.clone(), guard_store_path);
            let steam = SteamService::with_backends(
                Arc::new(auth_backend),
                Arc::new(WinTokenStorage::new()),
                Arc::new(NativeCdnBackend),
                Arc::new(UnconfiguredServerBackend),
                http,
            )
            .expect("failed to initialize SteamService");

            let state = AppState {
                config_path,
                config: Arc::new(RwLock::new(loaded_cfg)),
                steam: Arc::new(steam),
                ipc: Arc::new(tokio::sync::Mutex::new(None)),
                running_game: Arc::new(RwLock::new(None)),
                link_ops: Arc::new(WinFileLinkOps),
                process_launcher: Arc::new(WinProcessLauncher),
                profile_vdf_synced: Arc::new(RwLock::new(false)),
                qr_challenge_id: Arc::new(RwLock::new(None)),
            };

            app.manage(state);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // App / Config / Game
            commands::get_app_state,
            commands::get_config,
            commands::save_config,
            commands::detect_game_layout,
            commands::launch_game,
            commands::stop_game,
            commands::get_running_game,
            commands::get_dxvk_conf,
            commands::save_dxvk_conf,
            commands::open_path,
            // Addons / Mounts
            commands::scan_addons,
            commands::set_addon_enabled,
            commands::detect_addon_conflicts,
            commands::get_gma_info,
            commands::get_mount_cfg,
            commands::save_mount_cfg,
            commands::create_workshop_junction,
            // Logs / Crash Dumps
            commands::list_log_files,
            commands::read_log_tail,
            commands::get_lua_errors,
            commands::get_dxvk_summary,
            commands::scan_crash_dumps,
            commands::analyze_crash_dump,
            // Steam Service (Account-gated)
            commands::steam_get_status,
            commands::steam_get_logs,
            commands::steam_login_password,
            commands::steam_start_qr_login,
            commands::steam_poll_qr_login,
            commands::steam_submit_guard,
            commands::steam_logout,
            commands::steam_get_profile,
            commands::steam_sync_profile_vdf,
            commands::steam_parse_workshop_input,
            commands::steam_get_workshop_info,
            commands::steam_get_collection_info,
            commands::steam_enqueue_download,
            commands::steam_list_downloads,
            commands::steam_cancel_download,
            commands::steam_query_servers,
            commands::steam_request_auth_ticket,
            commands::steam_ipc_status,
            commands::steam_ipc_toggle,
        ])
        .run(tauri::generate_context!())
        .expect("error while running OpenGMod Tools");
}
