//! Tauri v2 desktop application shell for OpenGMod Tools.

pub mod commands;
pub mod platform_win;
pub mod tray_icon_data;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use opengmod_steam::{
    build_http_client, default_ipc_discovery_path, start_ipc_server_with_options, IpcConfig,
    IpcDiscoveryFile, IpcServerHandle, IpcServerOptions, NativeCdnBackend, SteamService,
    SteamVentAuthBackend, UiFocusRequest, UnconfiguredServerBackend,
};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager};

use crate::commands::UiAppConfig;
use crate::platform_win::{
    SingleInstanceGuard, WinFileLinkOps, WinProcessLauncher, WinTokenStorage,
};

const SINGLE_INSTANCE_MUTEX: &str = "Local\\OpenGModTools_SingleInstance";
const MAIN_WINDOW_LABEL: &str = "main";
const TRAY_ID: &str = "main-tray";
const ALLOWED_CLI_TABS: &[&str] = &[
    "dashboard",
    "launch",
    "steam",
    "workshop",
    "addons",
    "logs",
    "settings",
];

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
    pub quitting: Arc<AtomicBool>,
    pub pending_navigation: Mutex<Option<UiFocusRequest>>,
    pub _instance_guard: Option<SingleInstanceGuard>,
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

// ---------------------------------------------------------------------------
// CLI arguments
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CliArgs {
    silent: bool,
    minimized: bool,
    tab: Option<String>,
    workshop_id: Option<String>,
    with_game: bool,
}

fn normalize_tab(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    ALLOWED_CLI_TABS
        .iter()
        .find(|tab| **tab == trimmed)
        .map(|tab| (*tab).to_string())
}

fn normalize_workshop_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match trimmed.parse::<u64>() {
        Ok(value) if value > 0 => Some(trimmed.to_string()),
        _ => None,
    }
}

fn parse_cli_args<I: IntoIterator<Item = String>>(args: I) -> CliArgs {
    let mut cli = CliArgs::default();
    let mut iter = args.into_iter();
    // Skip the executable path.
    let _ = iter.next();

    while let Some(arg) = iter.next() {
        if arg == "--silent" {
            cli.silent = true;
        } else if arg == "--minimized" {
            cli.minimized = true;
        } else if arg == "--with-game" {
            cli.with_game = true;
        } else if arg == "--tab" {
            if let Some(value) = iter.next() {
                if let Some(tab) = normalize_tab(&value) {
                    cli.tab = Some(tab);
                }
            }
        } else if arg == "--workshop-id" {
            if let Some(value) = iter.next() {
                if let Some(id) = normalize_workshop_id(&value) {
                    cli.workshop_id = Some(id);
                }
            }
        } else if let Some(value) = arg.strip_prefix("--tab=") {
            if let Some(tab) = normalize_tab(value) {
                cli.tab = Some(tab);
            }
        } else if let Some(value) = arg.strip_prefix("--workshop-id=") {
            if let Some(id) = normalize_workshop_id(value) {
                cli.workshop_id = Some(id);
            }
        }
        // Unknown arguments are ignored.
    }

    if cli.workshop_id.is_some() {
        cli.tab = Some("workshop".to_string());
    }
    cli
}

// ---------------------------------------------------------------------------
// Single instance wake-up
// ---------------------------------------------------------------------------

fn wake_existing_instance(cli: &CliArgs) {
    let _ = try_wake_existing_instance(cli);
}

fn try_wake_existing_instance(cli: &CliArgs) -> Option<()> {
    let path = default_ipc_discovery_path();
    let raw = std::fs::read_to_string(&path).ok()?;
    let file: IpcDiscoveryFile = serde_json::from_str(&raw).ok()?;
    if !platform_win::is_pid_alive(file.pid) {
        return None;
    }

    let port_text = file.url.strip_prefix("http://127.0.0.1:")?;
    let port = port_text.trim_end_matches('/').parse::<u16>().ok()?;
    if port == 0 {
        return None;
    }
    let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().ok()?;

    let body = serde_json::to_vec(&UiFocusRequest {
        tab: cli.tab.clone(),
        workshop_id: cli.workshop_id.clone(),
    })
    .ok()?;

    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let head = format!(
        "POST /v1/ui/focus HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
        token = file.token,
        len = body.len()
    );
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(&body).ok()?;
    let _ = stream.flush();

    // Drain the response best-effort; the result is not needed.
    let mut buf = [0u8; 512];
    let _ = stream.read(&mut buf);
    Some(())
}

// ---------------------------------------------------------------------------
// IPC lifecycle helpers
// ---------------------------------------------------------------------------

/// Start the loopback IPC server if it is not already running.
pub(crate) async fn ensure_ipc_running(
    app: &tauri::AppHandle,
    state: &AppState,
) -> Result<(), String> {
    let mut guard = state.ipc.lock().await;
    if let Some(handle) = guard.as_ref() {
        if handle.status().running {
            return Ok(());
        }
    }

    let app_handle = app.clone();
    let focus_callback: Arc<dyn Fn(UiFocusRequest) + Send + Sync + 'static> =
        Arc::new(move |request: UiFocusRequest| {
            let state = app_handle.state::<AppState>();
            let auto_focus = state
                .config
                .read()
                .map(|cfg| cfg.auto_focus_on_request)
                .unwrap_or(true);
            if !auto_focus {
                return;
            }
            if let Ok(mut pending) = state.pending_navigation.lock() {
                *pending = Some(request.clone());
            }
            show_main_window(&app_handle);
            let payload = serde_json::json!({
                "tab": request.tab,
                "workshop_id": request.workshop_id,
            });
            let _ = app_handle.emit("ogm://navigate", payload);
        });

    let options = IpcServerOptions {
        discovery_file: Some(default_ipc_discovery_path()),
        focus_callback: Some(focus_callback),
        ..IpcServerOptions::default()
    };

    let handle = start_ipc_server_with_options(
        (*state.steam).clone(),
        IpcConfig::loopback_ephemeral(),
        options,
    )
    .await
    .map_err(|err| format!("启动 IPC 服务失败: {err}"))?;

    *guard = Some(handle);
    Ok(())
}

/// Stop the loopback IPC server (if any) and remove the discovery file.
pub(crate) async fn stop_ipc_and_cleanup(state: &AppState) {
    let handle = {
        let mut guard = state.ipc.lock().await;
        guard.take()
    };
    if let Some(handle) = handle {
        handle.shutdown().await;
    }
    let _ = std::fs::remove_file(default_ipc_discovery_path());
}

/// Bring the main window to the front and focus it.
pub(crate) fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_always_on_top(true);
        let _ = window.set_always_on_top(false);
        let _ = window.set_focus();
    }
}

// ---------------------------------------------------------------------------
// Tray icon
// ---------------------------------------------------------------------------

fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    let open_main = MenuItem::with_id(app, "open_main", "打开主界面", true, None::<&str>)?;
    let open_workshop =
        MenuItem::with_id(app, "open_workshop", "打开创意工坊", true, None::<&str>)?;
    let launch_game_item =
        MenuItem::with_id(app, "launch_game", "启动游戏", true, None::<&str>)?;
    let status_item = MenuItem::with_id(app, "status", "运行中: --", false, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &open_main,
            &open_workshop,
            &launch_game_item,
            &status_item,
            &separator,
            &quit_item,
        ],
    )?;

    let icon = tauri::image::Image::new_owned(
        tray_icon_data::TRAY_ICON_RGBA.to_vec(),
        tray_icon_data::TRAY_ICON_WIDTH,
        tray_icon_data::TRAY_ICON_HEIGHT,
    );

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .menu(&menu)
        .tooltip("OpenGMod Tools")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let id: &str = event.id().as_ref();
            match id {
                "open_main" => show_main_window(app),
                "open_workshop" => {
                    show_main_window(app);
                    let _ = app.emit(
                        "ogm://navigate",
                        serde_json::json!({ "tab": "workshop", "workshop_id": null }),
                    );
                }
                "launch_game" => handle_tray_launch_game(app),
                "quit" => handle_tray_quit(app),
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => show_main_window(tray.app_handle()),
            _ => {}
        })
        .build(app)?;

    spawn_tray_status_loop(app, status_item);
    Ok(())
}

fn handle_tray_launch_game(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    if commands::current_running_game_info(&state).running {
        show_main_window(app);
        let _ = app.emit(
            "ogm://notice",
            serde_json::json!({ "tone": "info", "message": "游戏已在运行" }),
        );
        return;
    }

    let cfg = match state.config.read() {
        Ok(guard) => guard.clone(),
        Err(_) => {
            show_main_window(app);
            let _ = app.emit(
                "ogm://notice",
                serde_json::json!({ "tone": "err", "message": "配置锁已损坏" }),
            );
            return;
        }
    };

    let profile = cfg
        .profiles
        .iter()
        .find(|p| p.id == cfg.active_profile_id)
        .or_else(|| cfg.profiles.first())
        .cloned();
    let Some(profile) = profile else {
        show_main_window(app);
        let _ = app.emit(
            "ogm://notice",
            serde_json::json!({ "tone": "err", "message": "尚未配置启动配置，请先在启动页创建" }),
        );
        return;
    };

    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app_handle.state::<AppState>();
        match commands::launch_game_inner(&app_handle, &state, &profile).await {
            Ok(_) => {
                let _ = app_handle.emit(
                    "ogm://notice",
                    serde_json::json!({ "tone": "ok", "message": "已启动游戏" }),
                );
            }
            Err(err) => {
                show_main_window(&app_handle);
                let _ = app_handle.emit(
                    "ogm://notice",
                    serde_json::json!({ "tone": "err", "message": err }),
                );
            }
        }
    });
}

fn handle_tray_quit(app: &tauri::AppHandle) {
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app_handle.state::<AppState>();
        state.quitting.store(true, Ordering::SeqCst);
        stop_ipc_and_cleanup(&state).await;
        app_handle.exit(0);
    });
}

fn spawn_tray_status_loop(app: &tauri::AppHandle, status_item: MenuItem<tauri::Wry>) {
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut last_text = String::new();
        loop {
            let state = app_handle.state::<AppState>();
            let (ipc_running, ipc_addr, game_connected) = {
                let guard = state.ipc.lock().await;
                match guard.as_ref() {
                    Some(handle) => {
                        let status = handle.status();
                        let activity = handle.activity();
                        (status.running, status.addr, activity.connected)
                    }
                    None => (false, None, false),
                }
            };
            let steam_label = if state.steam.is_logged_in() {
                "已登录"
            } else {
                "未登录"
            };
            let ipc_label = if ipc_running {
                match ipc_addr {
                    Some(addr) => format!("运行中: {addr}"),
                    None => "运行中".to_string(),
                }
            } else {
                "未启动".to_string()
            };
            let game_label = if game_connected {
                "已连接"
            } else {
                "未连接"
            };
            let text = format!("IPC: {ipc_label} | Steam: {steam_label} | 游戏: {game_label}");
            if text != last_text {
                let tooltip = format!("OpenGMod Tools - {text}");
                let _ = status_item.set_text(&text);
                if let Some(tray) = app_handle.tray_by_id(TRAY_ID) {
                    let _ = tray.set_tooltip(Some(tooltip));
                }
                last_text = text;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Entry point invoked from `src-tauri/src/main.rs` and mobile/desktop targets.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let cli = parse_cli_args(std::env::args());
    let instance_guard = platform_win::try_acquire_single_instance(SINGLE_INSTANCE_MUTEX);
    if instance_guard.is_none() {
        // Another instance owns the mutex: ask it to focus the requested view.
        wake_existing_instance(&cli);
        std::process::exit(0);
    }

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            let config_dir = app
                .path()
                .app_config_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("opengmod-tools"));
            let _ = std::fs::create_dir_all(&config_dir);
            let config_path = config_dir.join("config.json");
            let loaded_cfg = load_ui_config(&config_path);

            let hide_on_start = cli.silent || cli.minimized || loaded_cfg.start_minimized;
            let should_start_ipc =
                loaded_cfg.ipc_auto_start || cli.with_game || cli.silent || cli.minimized;

            let pending_navigation = if cli.workshop_id.is_some() {
                Some(UiFocusRequest {
                    tab: Some("workshop".to_string()),
                    workshop_id: cli.workshop_id.clone(),
                })
            } else {
                cli.tab.clone().map(|tab| UiFocusRequest {
                    tab: Some(tab),
                    workshop_id: None,
                })
            };

            let http = build_http_client().expect("failed to build rustls HTTP client");
            let guard_store_path = config_dir.join("steam_guard.dat");
            let auth_backend =
                SteamVentAuthBackend::with_guard_store_path(http.clone(), guard_store_path);
            let token_storage = Arc::new(WinTokenStorage::new());
            let steam = SteamService::with_backends(
                Arc::new(auth_backend),
                token_storage.clone(),
                Arc::new(NativeCdnBackend),
                Arc::new(UnconfiguredServerBackend),
                http,
            )
            .expect("failed to initialize SteamService");
            steam.set_system_proxy_provider(Arc::new(platform_win::read_system_proxy));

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
                quitting: Arc::new(AtomicBool::new(false)),
                pending_navigation: Mutex::new(pending_navigation),
                _instance_guard: instance_guard,
            };

            app.manage(state);

            // Apply saved proxy configuration before spawning network tasks.
            {
                let state = app.state::<AppState>();
                let cfg_clone = state.config.read().ok().map(|cfg| cfg.clone());
                if let Some(cfg_clone) = cfg_clone {
                    if let Err(err) = commands::apply_proxy_config_from_ui(&state, &cfg_clone) {
                        state.steam.record_log(
                            "warn",
                            "proxy",
                            format!("failed to apply saved proxy config on startup: {err}"),
                        );
                    }
                }
            }

            // Clean up stale ipc.json left behind by a dead process so source-engine
            // does not wait for a timeout before falling back.
            {
                let ipc_path = default_ipc_discovery_path();
                if let Ok(raw) = std::fs::read_to_string(&ipc_path) {
                    if let Ok(file) = serde_json::from_str::<IpcDiscoveryFile>(&raw) {
                        if !platform_win::is_pid_alive(file.pid) {
                            let _ = std::fs::remove_file(&ipc_path);
                        }
                    }
                }
            }

            if !hide_on_start {
                show_main_window(app.handle());
            }

            if should_start_ipc {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = app_handle.state::<AppState>();
                    let _ = ensure_ipc_running(&app_handle, &state).await;
                });
            }

            // Auto-restore saved Steam session from Windows Credential Manager (never stores passwords).
            {
                let app_handle = app.handle().clone();
                let storage = token_storage.clone();
                tauri::async_runtime::spawn(async move {
                    use opengmod_steam::TokenStorage;
                    let state = app_handle.state::<AppState>();
                    match storage.list_accounts() {
                        Ok(accounts) => {
                            if let Some(account) = accounts.first() {
                                state.steam.record_log(
                                    "info",
                                    "startup",
                                    format!("attempting auto-restore for saved account '{account}'"),
                                );
                                state
                                    .steam
                                    .auth_gate()
                                    .set_state(opengmod_steam::AuthState::Connecting);
                                commands::emit_steam_status(&app_handle, &state);
                                match state.steam.login_with_saved_token(account).await {
                                    Ok(auth_state) => {
                                        let logged_in = matches!(
                                            auth_state,
                                            opengmod_steam::AuthState::LoggedIn(_)
                                        );
                                        state.steam.record_log(
                                            "info",
                                            "startup",
                                            format!(
                                                "auto-restore finished for '{account}' (logged_in={logged_in})"
                                            ),
                                        );
                                        if logged_in {
                                            if let Ok((_, game_dir)) =
                                                commands::active_root_and_game_dir(&state)
                                            {
                                                if state
                                                    .steam
                                                    .sync_profile_vdf(&game_dir)
                                                    .await
                                                    .is_ok()
                                                {
                                                    if let Ok(mut synced) =
                                                        state.profile_vdf_synced.write()
                                                    {
                                                        *synced = true;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        state.steam.record_log(
                                            "warn",
                                            "startup",
                                            format!(
                                                "auto-restore failed for '{account}': {}",
                                                err.code()
                                            ),
                                        );
                                    }
                                }
                                commands::emit_steam_status(&app_handle, &state);
                            } else {
                                state.steam.record_log(
                                    "info",
                                    "startup",
                                    "no saved Steam accounts found in credential storage",
                                );
                            }
                        }
                        Err(err) => {
                            state.steam.record_log(
                                "warn",
                                "startup",
                                format!("failed to enumerate saved Steam accounts: {err}"),
                            );
                        }
                    }
                    commands::persist_steam_logs_best_effort(&state, &state.steam.logs());
                });
            }

            setup_tray(app.handle())?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                let close_to_tray = state
                    .config
                    .read()
                    .map(|cfg| cfg.close_to_tray)
                    .unwrap_or(true);
                if close_to_tray && !state.quitting.load(Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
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
            commands::get_autostart_status,
            commands::set_autostart,
            commands::get_follow_game_launch_info,
            commands::get_game_connection_status,
            commands::take_pending_navigation,
            commands::launch_companion_background,
            commands::get_system_proxy,
            commands::test_proxy,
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
            commands::steam_browse_workshop,
            commands::steam_get_workshop_info,
            commands::steam_get_collection_info,
            commands::steam_enqueue_download,
            commands::steam_list_downloads,
            commands::steam_cancel_download,
            commands::steam_remove_download,
            commands::steam_clear_finished_downloads,
            commands::steam_retry_download,
            commands::steam_query_servers,
            commands::steam_request_auth_ticket,
            commands::steam_ipc_status,
            commands::steam_ipc_toggle,
        ])
        .build(tauri::generate_context!())
        .expect("error while building OpenGMod Tools");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            let state = app_handle.state::<AppState>();
            tauri::async_runtime::block_on(stop_ipc_and_cleanup(&state));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_cli_defaults() {
        let cli = parse_cli_args(args(&["opengmod-tools.exe"]));
        assert_eq!(cli, CliArgs::default());
    }

    #[test]
    fn parse_cli_flags_and_values() {
        let cli = parse_cli_args(args(&[
            "opengmod-tools.exe",
            "--silent",
            "--minimized",
            "--with-game",
            "--tab=settings",
            "--workshop-id",
            "12345",
        ]));
        assert!(cli.silent);
        assert!(cli.minimized);
        assert!(cli.with_game);
        assert_eq!(cli.workshop_id.as_deref(), Some("12345"));
        assert_eq!(cli.tab.as_deref(), Some("workshop"));
    }

    #[test]
    fn parse_cli_ignores_unknown_and_invalid() {
        let cli = parse_cli_args(args(&[
            "opengmod-tools.exe",
            "--tab",
            "unknown-tab",
            "--workshop-id=abc",
            "--whatever",
            "--tab",
            "logs",
        ]));
        assert_eq!(cli.tab.as_deref(), Some("logs"));
        assert!(cli.workshop_id.is_none());
        assert!(!cli.silent);
    }

    #[test]
    fn parse_cli_workshop_id_zero_ignored() {
        let cli = parse_cli_args(args(&[
            "opengmod-tools.exe",
            "--workshop-id",
            "0",
            "--tab",
            "steam",
        ]));
        assert!(cli.workshop_id.is_none());
        assert_eq!(cli.tab.as_deref(), Some("steam"));
    }

    #[test]
    fn parse_cli_equals_forms() {
        let cli = parse_cli_args(args(&[
            "opengmod-tools.exe",
            "--tab=addons",
            "--workshop-id=987654321",
        ]));
        assert_eq!(cli.workshop_id.as_deref(), Some("987654321"));
        assert_eq!(cli.tab.as_deref(), Some("workshop"));
    }
}
