//! Tauri v2 command handlers bridging `opengmod-core`, `opengmod-steam`, and
//! the React frontend DTO contract (`src/types/models.ts`).

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use opengmod_core::addons::{
    detect_conflicts, scan_all_addons, set_addon_enabled as core_set_addon_enabled, AddonEntry,
    AddonSource,
};
use opengmod_core::config::{LaunchProfile as CoreLaunchProfile, PlatformKind};
use opengmod_core::game::{
    build_launch_args, detect_game_layout as core_detect_game_layout, format_dxvk_conf,
    parse_dxvk_conf, read_dxvk_conf, write_dxvk_conf,
};
use opengmod_core::gma::read_gma_info;
use opengmod_core::logs::{
    analyze_minidump, list_log_files as core_list_log_files, parse_dxvk_summary, parse_lua_errors,
    read_log_tail as core_read_log_tail, scan_crash_dumps as core_scan_crash_dumps, LogSourceKind,
    MinidumpReport,
};
use opengmod_core::platform::{FileLinkOps, ProcessLauncher, ProcessSpec};
use opengmod_core::vdf::{read_mount_cfg, write_mount_cfg};
use opengmod_core::atomic_write;
use opengmod_steam::{
    default_ipc_discovery_path, redact_proxy_url, AuthState as SteamAuthState,
    DownloadStatus as SteamDownloadStatus, DownloadTask as SteamDownloadTask, ProxyConfig,
    ProxyMode, ProxyTestResult, ServerQueryFilter as SteamServerQueryFilter, SteamError,
    SteamGuardKind, SteamLogEntry, UiFocusRequest, WorkshopBrowseQuery, WorkshopBrowseSort,
    DEFAULT_CONNECTIVITY_TEST_URL, GARRYSMOD_APP_ID, PROFILE_VDF_FILENAME, VAC_SUPPORTED,
    VAC_UNSUPPORTED_REASON,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::platform_win::{self, open_local_path, WinProcessLauncher};
use crate::{ensure_ipc_running, AppState, TrackedGame};

// ---------------------------------------------------------------------------
// Frontend DTO definitions (matching src/types/models.ts exactly)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiGameInstance {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub game_dir: String,
    pub executable: String,
    pub platform: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiLaunchProfile {
    pub id: String,
    pub name: String,
    pub branch: String,
    pub windowed: bool,
    pub noborder: bool,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    pub novid: bool,
    pub console: bool,
    pub condebug: bool,
    pub nocrashdialog: bool,
    pub nosteam: bool,
    pub insecure: bool,
    pub nomouse: bool,
    pub nojoy: bool,
    pub nosound: bool,
    pub map: String,
    pub mat_picmip: Option<i32>,
    pub extra_args: String,
}

impl Default for UiLaunchProfile {
    fn default() -> Self {
        Self {
            id: "default".to_string(),
            name: "默认启动（无参数）".to_string(),
            branch: String::new(),
            windowed: false,
            noborder: false,
            width: None,
            height: None,
            novid: false,
            console: false,
            condebug: false,
            nocrashdialog: false,
            nosteam: false,
            insecure: false,
            nomouse: false,
            nojoy: false,
            nosound: false,
            map: String::new(),
            mat_picmip: None,
            extra_args: String::new(),
        }
    }
}

impl UiLaunchProfile {
    fn to_core(&self) -> CoreLaunchProfile {
        let extra_args = self
            .extra_args
            .split_whitespace()
            .map(ToOwned::to_owned)
            .collect();
        CoreLaunchProfile {
            id: self.id.clone(),
            name: self.name.clone(),
            branch: self.branch.clone(),
            windowed: self.windowed,
            noborder: self.noborder,
            width: self.width.filter(|&w| w > 0),
            height: self.height.filter(|&h| h > 0),
            novid: self.novid,
            console: self.console,
            condebug: self.condebug,
            nocrashdialog: self.nocrashdialog,
            nosteam: self.nosteam,
            insecure: self.insecure,
            nomouse: self.nomouse,
            nojoy: self.nojoy,
            nosound: self.nosound,
            map: (!self.map.trim().is_empty()).then(|| self.map.trim().to_string()),
            mat_picmip: self.mat_picmip,
            extra_args,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiAppConfig {
    pub active_instance_id: String,
    pub active_profile_id: String,
    pub instances: Vec<UiGameInstance>,
    pub profiles: Vec<UiLaunchProfile>,
    pub steam_install_path: Option<String>,
    pub theme: String,
    pub developer_mode: bool,
    #[serde(default = "default_true", alias = "auto_start_ipc")]
    pub ipc_auto_start: bool,
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default)]
    pub start_minimized: bool,
    #[serde(default)]
    pub auto_start_on_boot: bool,
    #[serde(default = "default_true")]
    pub auto_focus_on_request: bool,
    #[serde(default = "default_true")]
    pub follow_game_launch: bool,
    #[serde(default = "default_proxy_mode")]
    pub proxy_mode: String,
    #[serde(default)]
    pub proxy_url: Option<String>,
}

fn default_proxy_mode() -> String {
    "system".to_string()
}

impl Default for UiAppConfig {
    fn default() -> Self {
        let default_root = Path::new(r"D:\srceng\gmos\GarrysMod");
        let mut instances = Vec::new();
        let mut active_instance_id = String::new();

        if default_root.join("garrysmod").join("gameinfo.txt").is_file() {
            let platform = format!("{:?}", PlatformKind::current());
            instances.push(UiGameInstance {
                id: "default".to_string(),
                name: "Garry's Mod".to_string(),
                root_path: default_root.to_string_lossy().into_owned(),
                game_dir: "garrysmod".to_string(),
                executable: PlatformKind::current().default_executable().to_string(),
                platform,
            });
            active_instance_id = "default".to_string();
        }

        let profile = UiLaunchProfile::default();
        let active_profile_id = profile.id.clone();

        Self {
            active_instance_id,
            active_profile_id,
            instances,
            profiles: vec![profile],
            steam_install_path: None,
            theme: "system".to_string(),
            developer_mode: false,
            ipc_auto_start: true,
            close_to_tray: true,
            start_minimized: false,
            auto_start_on_boot: false,
            auto_focus_on_request: true,
            follow_game_launch: true,
            proxy_mode: default_proxy_mode(),
            proxy_url: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UiGameLayout {
    pub root_path: String,
    pub game_dir: String,
    pub executable: Option<String>,
    pub arch: String,
    pub has_gameinfo: bool,
    pub has_dxvk_conf: bool,
    pub maps: Vec<String>,
    pub available_executables: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunningGameInfo {
    pub running: bool,
    pub pid: Option<u32>,
    pub executable: Option<String>,
    pub started_at: Option<String>,
    pub elapsed_seconds: u64,
    pub command_line: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiDxvkConf {
    pub raw_content: String,
    pub hud: Option<String>,
    pub hud_fps_enabled: bool,
    pub file_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiAddonEntry {
    pub id: String,
    pub name: String,
    pub source: String,
    pub path: String,
    pub workshop_id: Option<String>,
    pub enabled: bool,
    pub is_link: bool,
    pub link_target: Option<String>,
    pub broken_link: bool,
    pub size_bytes: u64,
    pub gma_path: Option<String>,
    pub is_legacy_bin: bool,
    pub file_count: Option<usize>,
    pub author: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiGmaFileEntry {
    pub name: String,
    pub size: u64,
    pub crc: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiGmaInfo {
    pub path: String,
    pub version: u8,
    pub steamid: String,
    pub timestamp: u64,
    pub required_content: Vec<String>,
    pub title: String,
    pub description: String,
    pub author: String,
    pub addon_version: i32,
    pub is_legacy_bin: bool,
    pub files: Vec<UiGmaFileEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiDuplicateWorkshopConflict {
    pub workshop_id: String,
    pub addon_ids: Vec<String>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiOverlappingPathConflict {
    pub relative_path: String,
    pub addon_ids: Vec<String>,
    pub addon_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiConflictReport {
    pub duplicate_workshop_ids: Vec<UiDuplicateWorkshopConflict>,
    pub broken_links: Vec<UiAddonEntry>,
    pub overlapping_paths: Vec<UiOverlappingPathConflict>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiMountCfgEntry {
    pub key: String,
    pub path: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiMountCfg {
    pub file_path: String,
    pub entries: Vec<UiMountCfgEntry>,
    pub raw_content: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiLogFileInfo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size_bytes: u64,
    pub modified_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiLogChunk {
    pub path: String,
    pub content: String,
    pub next_offset: u64,
    pub total_bytes: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiLuaErrorGroup {
    pub signature: String,
    pub message: String,
    pub count: usize,
    pub realm: String,
    pub addon_hint: Option<String>,
    pub last_line: Option<usize>,
    pub stack_trace: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiDxvkSummary {
    pub version: Option<String>,
    pub arch: Option<String>,
    pub gpu: Option<String>,
    pub driver: Option<String>,
    pub vulkan_api: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiCrashDumpEntry {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub modified_at: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiMinidumpModule {
    pub name: String,
    pub base_addr: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiMinidumpException {
    pub thread_id: u32,
    pub code: u32,
    pub code_name: String,
    pub address: u64,
    pub fault_module: Option<String>,
    pub fault_offset: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiMinidumpReport {
    pub path: String,
    pub size_bytes: u64,
    pub arch: String,
    pub timestamp_epoch: u64,
    pub stream_count: u32,
    pub os_version: Option<String>,
    pub exception: Option<UiMinidumpException>,
    pub module_count: usize,
    pub modules: Vec<UiMinidumpModule>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CrashDumpAnalysis {
    pub dump_path: String,
    pub ok: bool,
    pub summary: String,
    pub output: String,
    pub report: Option<UiMinidumpReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiAccountSession {
    pub steamid64: String,
    pub account_name: String,
    pub personaname: String,
    pub avatar_url: Option<String>,
    pub owns_gmod: Option<bool>,
    pub vac_supported: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state")]
pub enum UiAuthState {
    LoggedOut,
    Connecting,
    AwaitingQr {
        challenge_url: String,
        challenge_id: Option<String>,
    },
    AwaitingSteamGuard {
        kind: String,
        hint: Option<String>,
    },
    LoggedIn {
        session: UiAccountSession,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct UiSteamLogEntry {
    pub ts_epoch_ms: u64,
    pub level: String,
    pub scope: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SteamStatusResponse {
    pub auth: UiAuthState,
    pub logged_in: bool,
    pub vac_supported: bool,
    pub vac_reason: String,
    pub profile_vdf_path: Option<String>,
    pub profile_vdf_synced: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiPlayerProfile {
    pub steamid64: String,
    pub personaname: String,
    pub avatar_file: Option<String>,
    pub avatar_url: Option<String>,
    pub avatar_data_url: Option<String>,
    pub owns_gmod: Option<bool>,
    pub synced_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncProfileVdfResult {
    pub path: Option<String>,
    pub synced: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UiWorkshopBrowseQuery {
    pub search_text: Option<String>,
    pub sort: WorkshopBrowseSort,
    pub tag: Option<String>,
    pub page: u32,
    pub days: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiWorkshopBrowseItem {
    pub id: String,
    pub title: String,
    pub author: String,
    pub author_url: Option<String>,
    pub preview_url: Option<String>,
    pub rating_image_url: Option<String>,
    pub rating_stars: Option<u8>,
    pub file_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiWorkshopBrowseResult {
    pub page: u32,
    pub total_pages: Option<u32>,
    pub total_items: Option<u32>,
    pub items: Vec<UiWorkshopBrowseItem>,
    pub source_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiWorkshopItem {
    pub published_file_id: String,
    pub title: String,
    pub author: String,
    pub author_steamid: Option<String>,
    pub description: String,
    pub file_size: u64,
    pub tags: Vec<String>,
    pub required_ids: Vec<String>,
    pub preview_url: Option<String>,
    pub time_updated: Option<u64>,
    pub subscriptions: Option<u64>,
    pub already_mounted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiWorkshopCollection {
    pub collection_id: String,
    pub title: String,
    pub description: String,
    pub items: Vec<UiWorkshopItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiDownloadTask {
    pub id: String,
    pub published_file_id: String,
    pub title: String,
    pub status: String,
    pub progress: f32,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub target_path: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiServerEntry {
    pub addr: String,
    pub name: String,
    pub map: String,
    pub gamemode: String,
    pub players: u32,
    pub max_players: u32,
    pub ping_ms: u32,
    pub vac_secured: bool,
    pub password_protected: bool,
    pub joinable: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UiServerQueryFilter {
    pub map: Option<String>,
    pub gamemode: Option<String>,
    pub non_vac_only: Option<bool>,
    pub not_empty: Option<bool>,
    pub search: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiAuthTicketResult {
    pub supported: bool,
    pub vac_supported: bool,
    pub owns_gmod: Option<bool>,
    pub ticket_hex: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiIpcStatus {
    pub running: bool,
    pub bind_addr: Option<String>,
    pub port: Option<u16>,
    pub token_preview: Option<String>,
    pub vac_supported: bool,
    pub logged_in: bool,
    pub endpoints: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiAutostartStatus {
    pub supported: bool,
    pub enabled: bool,
    pub registered_command: Option<String>,
    pub current_exe: Option<String>,
    pub exe_matches: bool,
}

impl From<platform_win::AutostartStatus> for UiAutostartStatus {
    fn from(status: platform_win::AutostartStatus) -> Self {
        Self {
            supported: status.supported,
            enabled: status.enabled,
            registered_command: status.registered_command,
            current_exe: status.current_exe,
            exe_matches: status.exe_matches,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UiGameConnection {
    pub connected: bool,
    pub last_seen_at: Option<String>,
    pub client_user_agent: Option<String>,
    pub request_count: u64,
    pub ipc_running: bool,
    pub ipc_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FollowGameLaunchInfo {
    pub exe_path: String,
    pub command_line: String,
    pub script: String,
    pub ipc_json_path: String,
    pub start_minimized: bool,
    pub follow_game_launch_enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppStateSummary {
    pub version: String,
    pub config: UiAppConfig,
    pub layout: Option<UiGameLayout>,
    pub running_game: RunningGameInfo,
    pub steam_status: SteamStatusResponse,
    pub ipc_status: UiIpcStatus,
    pub addon_count: usize,
    pub enabled_addon_count: usize,
    pub workshop_count: usize,
    pub lua_error_count: usize,
    pub crash_dump_count: usize,
    pub platform: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetAddonEnabledResult {
    pub id: String,
    pub enabled: bool,
    pub updated_file: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct JunctionResult {
    pub workshop_id: String,
    pub source_path: String,
    pub target_path: String,
    pub created: bool,
    pub message: String,
}

// ---------------------------------------------------------------------------
// Conversion & helper utilities
// ---------------------------------------------------------------------------

const IPC_ENDPOINTS: &[&str] = &[
    "GET /v1/health",
    "GET /v1/status",
    "GET /v1/profile",
    "GET /v1/workshop/info/{id}",
    "POST /v1/workshop/download",
    "GET /v1/workshop/tasks",
    "GET /v1/servers",
    "POST /v1/auth/ticket",
    "POST /v1/ui/focus",
    "GET /v1/workshop/list",
];

fn active_instance(cfg: &UiAppConfig) -> Option<UiGameInstance> {
    cfg.instances
        .iter()
        .find(|i| i.id == cfg.active_instance_id)
        .or_else(|| cfg.instances.first())
        .cloned()
}

pub(crate) fn active_root_and_game_dir(state: &AppState) -> Result<(PathBuf, PathBuf), String> {
    let cfg = state
        .config
        .read()
        .map_err(|_| "配置锁已损坏".to_string())?
        .clone();
    let inst = active_instance(&cfg)
        .ok_or_else(|| "尚未配置游戏目录，请在设置页添加 GarrysMod 安装路径".to_string())?;
    let root = PathBuf::from(&inst.root_path);
    let game_dir = root.join(&inst.game_dir);
    Ok((root, game_dir))
}

fn unix_secs_to_iso(secs: u64) -> String {
    // Minimal UTC RFC-3339 formatter from Unix epoch seconds without external crate.
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    unix_secs_to_iso(secs)
}

fn platform_label() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn format_steam_error(err: SteamError) -> String {
    match err {
        SteamError::LoginRequired => "LoginRequired: 请先登录 Steam 账号后再使用在线功能".to_string(),
        other => format!("{}: {}", other.code(), other),
    }
}

fn map_source(src: AddonSource) -> &'static str {
    match src {
        AddonSource::LocalFolder => "LocalFolder",
        AddonSource::LocalGma => "LocalGma",
        AddonSource::ContentGarrysMod => "ContentGarrysMod",
        AddonSource::ContentWorkshop => "ContentWorkshop",
    }
}

fn map_addon(entry: &AddonEntry) -> UiAddonEntry {
    UiAddonEntry {
        id: entry.id.clone(),
        name: entry.name.clone(),
        source: map_source(entry.source).to_string(),
        path: entry.path.to_string_lossy().into_owned(),
        workshop_id: entry.workshop_id.clone(),
        enabled: entry.enabled,
        is_link: entry.is_link,
        link_target: entry
            .link_target
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        broken_link: entry.broken_link,
        size_bytes: entry.size_bytes,
        gma_path: entry
            .gma_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        is_legacy_bin: entry.has_legacy_bin,
        file_count: (entry.file_count > 0 || entry.gma_path.is_some()).then_some(entry.file_count),
        author: entry.author.clone(),
        description: entry.addon_type.clone(),
    }
}

fn map_log_kind(kind: LogSourceKind) -> &'static str {
    match kind {
        LogSourceKind::Engine => "Engine",
        LogSourceKind::Chromium => "Chromium",
        LogSourceKind::Dxvk => "Dxvk",
        LogSourceKind::LuaErrorsServer => "LuaErrorsServer",
        LogSourceKind::ServerLog => "ServerLog",
    }
}

fn map_guard_kind(kind: SteamGuardKind) -> &'static str {
    match kind {
        SteamGuardKind::Email => "Email",
        SteamGuardKind::Totp => "Totp",
        SteamGuardKind::DeviceConfirmation => "DeviceConfirmation",
    }
}

fn map_auth_state(state: SteamAuthState, challenge_id: Option<String>) -> UiAuthState {
    match state {
        SteamAuthState::LoggedOut => UiAuthState::LoggedOut,
        SteamAuthState::Connecting => UiAuthState::Connecting,
        SteamAuthState::AwaitingQr { challenge_url } => UiAuthState::AwaitingQr {
            challenge_url,
            challenge_id,
        },
        SteamAuthState::AwaitingSteamGuard { kind } => UiAuthState::AwaitingSteamGuard {
            kind: map_guard_kind(kind).to_string(),
            hint: None,
        },
        SteamAuthState::LoggedIn(session) => UiAuthState::LoggedIn {
            session: UiAccountSession {
                steamid64: session.steamid64,
                account_name: session.account_name,
                personaname: session.personaname,
                avatar_url: session.avatar_url,
                owns_gmod: session.owns_gmod,
                vac_supported: VAC_SUPPORTED,
            },
        },
    }
}

fn build_steam_status(state: &AppState) -> SteamStatusResponse {
    let auth_state = state.steam.auth_state();
    let logged_in = matches!(auth_state, SteamAuthState::LoggedIn(_));
    let challenge_id = if matches!(auth_state, SteamAuthState::AwaitingQr { .. }) {
        state.qr_challenge_id.read().ok().and_then(|g| g.clone())
    } else {
        None
    };
    let profile_vdf_path = active_root_and_game_dir(state)
        .ok()
        .map(|(_, gd)| gd.join("cfg").join(PROFILE_VDF_FILENAME).to_string_lossy().into_owned());
    let profile_vdf_synced = state
        .profile_vdf_synced
        .read()
        .map(|g| *g)
        .unwrap_or(false);

    SteamStatusResponse {
        auth: map_auth_state(auth_state, challenge_id),
        logged_in,
        vac_supported: VAC_SUPPORTED,
        vac_reason: VAC_UNSUPPORTED_REASON.to_string(),
        profile_vdf_path,
        profile_vdf_synced,
    }
}

fn token_preview(token: &str) -> String {
    if token.len() <= 10 {
        return "****".to_string();
    }
    let head = &token[..6];
    let tail = &token[token.len() - 4..];
    format!("{head}...{tail}")
}

async fn build_ipc_status(state: &AppState) -> UiIpcStatus {
    let guard = state.ipc.lock().await;
    let logged_in = state.steam.is_logged_in();
    match guard.as_ref() {
        Some(handle) => {
            let st = handle.status();
            UiIpcStatus {
                running: st.running,
                bind_addr: st.addr,
                port: st.port,
                token_preview: Some(token_preview(handle.bearer_token())),
                vac_supported: VAC_SUPPORTED,
                logged_in,
                endpoints: IPC_ENDPOINTS.iter().map(|s| (*s).to_string()).collect(),
            }
        }
        None => UiIpcStatus {
            running: false,
            bind_addr: None,
            port: None,
            token_preview: None,
            vac_supported: VAC_SUPPORTED,
            logged_in,
            endpoints: IPC_ENDPOINTS.iter().map(|s| (*s).to_string()).collect(),
        },
    }
}

fn map_download_task(task: SteamDownloadTask) -> UiDownloadTask {
    let downloaded_bytes = task.bytes_downloaded;
    let total_bytes = task.total_bytes;
    let (status, target_path, error) = match task.status {
        SteamDownloadStatus::Queued => {
            ("Queued".to_string(), Some(task.output_dir.clone()), None)
        }
        SteamDownloadStatus::Downloading { .. } => {
            ("Downloading".to_string(), Some(task.output_dir.clone()), None)
        }
        SteamDownloadStatus::Completed { output_path } => {
            ("Completed".to_string(), Some(output_path), None)
        }
        SteamDownloadStatus::Failed { error } => {
            ("Failed".to_string(), Some(task.output_dir.clone()), Some(error))
        }
        SteamDownloadStatus::Cancelled => {
            ("Cancelled".to_string(), Some(task.output_dir.clone()), None)
        }
    };
    UiDownloadTask {
        id: task.task_id,
        published_file_id: task.workshop_id.to_string(),
        title: task
            .title
            .unwrap_or_else(|| format!("工坊项目 #{}", task.workshop_id)),
        status,
        progress: task.progress_percent,
        downloaded_bytes,
        total_bytes,
        target_path,
        error,
        created_at: unix_secs_to_iso(task.created_at_epoch_ms / 1000),
    }
}

fn map_layout(layout: opengmod_core::game::GameLayout) -> UiGameLayout {
    UiGameLayout {
        root_path: layout.root_path.to_string_lossy().into_owned(),
        game_dir: layout.game_dir.to_string_lossy().into_owned(),
        executable: layout
            .executable_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned()),
        arch: layout.arch.as_str().to_string(),
        has_gameinfo: layout.gameinfo_path.is_some(),
        has_dxvk_conf: layout.has_dxvk_conf,
        maps: layout.maps,
        available_executables: layout
            .detected_executables
            .into_iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect(),
    }
}

pub(crate) fn current_running_game_info(state: &AppState) -> RunningGameInfo {
    if let Ok(mut slot) = state.running_game.write() {
        let info = slot.as_ref().and_then(|tracked| {
            let alive = state
                .process_launcher
                .is_running(opengmod_core::platform::ProcessHandle { pid: tracked.pid })
                .unwrap_or(false);
            alive.then(|| RunningGameInfo {
                running: true,
                pid: Some(tracked.pid),
                executable: Some(tracked.executable.clone()),
                started_at: Some(tracked.started_at.clone()),
                elapsed_seconds: tracked.started_instant.elapsed().as_secs(),
                command_line: Some(tracked.command_line.clone()),
            })
        });
        if let Some(running) = info {
            return running;
        }
        *slot = None;
    }

    let extra_exe = state
        .config
        .read()
        .ok()
        .and_then(|cfg| active_instance(&cfg))
        .map(|inst| inst.executable);
    if let Some((pid, name)) = WinProcessLauncher::find_running_game(extra_exe.as_deref()) {
        return RunningGameInfo {
            running: true,
            pid: Some(pid),
            executable: Some(name),
            started_at: None,
            elapsed_seconds: 0,
            command_line: None,
        };
    }

    RunningGameInfo {
        running: false,
        pid: None,
        executable: None,
        started_at: None,
        elapsed_seconds: 0,
        command_line: None,
    }
}

// ---------------------------------------------------------------------------
// App / Config / Game commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_app_state(state: State<'_, AppState>) -> Result<AppStateSummary, String> {
    let config = state
        .config
        .read()
        .map_err(|_| "配置锁已损坏".to_string())?
        .clone();

    let mut layout = None;
    let mut addon_count = 0usize;
    let mut enabled_addon_count = 0usize;
    let mut workshop_count = 0usize;
    let mut lua_error_count = 0usize;
    let mut crash_dump_count = 0usize;

    if let Some(inst) = active_instance(&config) {
        let root = PathBuf::from(&inst.root_path);
        if let Ok(det) = core_detect_game_layout(&root) {
            layout = Some(map_layout(det));
        }
        if let Ok(addons) = scan_all_addons(&root, state.link_ops.as_ref()) {
            addon_count = addons.len();
            enabled_addon_count = addons.iter().filter(|a| a.enabled).count();
            workshop_count = addons.iter().filter(|a| a.workshop_id.is_some()).count();
        }
        let lua_path = root.join(&inst.game_dir).join("lua_errors_server.txt");
        if lua_path.is_file() {
            if let Ok(text) = std::fs::read_to_string(&lua_path) {
                lua_error_count = parse_lua_errors(&text).iter().map(|g| g.count).sum();
            }
        }
        let temp_dir = std::env::temp_dir();
        crash_dump_count = core_scan_crash_dumps(&root, Some(&temp_dir)).len();
    }

    Ok(AppStateSummary {
        version: env!("CARGO_PKG_VERSION").to_string(),
        config,
        layout,
        running_game: current_running_game_info(&state),
        steam_status: build_steam_status(&state),
        ipc_status: build_ipc_status(&state).await,
        addon_count,
        enabled_addon_count,
        workshop_count,
        lua_error_count,
        crash_dump_count,
        platform: platform_label(),
    })
}

#[tauri::command]
pub fn get_config(state: State<'_, AppState>) -> Result<UiAppConfig, String> {
    state
        .config
        .read()
        .map(|g| g.clone())
        .map_err(|_| "配置锁已损坏".to_string())
}

#[tauri::command]
pub fn save_config(state: State<'_, AppState>, config: UiAppConfig) -> Result<UiAppConfig, String> {
    let mut json = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    json.push('\n');
    atomic_write(&state.config_path, json.as_bytes()).map_err(|e| e.to_string())?;

    {
        let mut guard = state
            .config
            .write()
            .map_err(|_| "配置锁已损坏".to_string())?;
        *guard = config.clone();
    }

    // Best-effort: keep the Windows Run registry entry in sync with the saved flag.
    let sync_result = if config.auto_start_on_boot {
        platform_win::set_autostart(true, config.start_minimized)
    } else {
        platform_win::set_autostart(false, config.start_minimized)
    };
    if let Err(err) = sync_result {
        eprintln!("[opengmod-tools] 同步开机自启动失败: {err}");
    }

    if let Err(err) = apply_proxy_config_from_ui(&state, &config) {
        return Err(format!("代理配置无效: {err}"));
    }

    Ok(config)
}

pub(crate) fn apply_proxy_config_from_ui(
    state: &AppState,
    cfg: &UiAppConfig,
) -> Result<Option<String>, String> {
    let mode = match cfg.proxy_mode.trim().to_ascii_lowercase().as_str() {
        "custom" => ProxyMode::Custom,
        "direct" => ProxyMode::Direct,
        _ => ProxyMode::System,
    };
    let proxy_cfg = ProxyConfig {
        mode,
        url: cfg
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
    };
    let sys_proxy = platform_win::read_system_proxy();
    let res = state
        .steam
        .set_proxy_config(&proxy_cfg, sys_proxy.as_deref())
        .map_err(format_steam_error);
    persist_steam_logs_best_effort(state, &state.steam.logs());
    res
}

#[tauri::command]
pub fn get_system_proxy() -> Result<Option<String>, String> {
    Ok(platform_win::read_system_proxy().map(|url| redact_proxy_url(&url)))
}

#[tauri::command]
pub async fn test_proxy(state: State<'_, AppState>) -> Result<ProxyTestResult, String> {
    let result = state
        .steam
        .test_connectivity(DEFAULT_CONNECTIVITY_TEST_URL)
        .await;
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    Ok(result)
}

#[tauri::command]
pub fn get_autostart_status() -> UiAutostartStatus {
    UiAutostartStatus::from(platform_win::get_autostart_status())
}

#[tauri::command]
pub fn set_autostart(
    state: State<'_, AppState>,
    enabled: bool,
    start_minimized: bool,
) -> Result<UiAutostartStatus, String> {
    let status = platform_win::set_autostart(enabled, start_minimized)?;

    let mut updated = state
        .config
        .read()
        .map_err(|_| "配置锁已损坏".to_string())?
        .clone();
    updated.auto_start_on_boot = enabled;
    updated.start_minimized = start_minimized;

    let mut json = serde_json::to_string_pretty(&updated).map_err(|e| e.to_string())?;
    json.push('\n');
    atomic_write(&state.config_path, json.as_bytes()).map_err(|e| e.to_string())?;

    {
        let mut guard = state
            .config
            .write()
            .map_err(|_| "配置锁已损坏".to_string())?;
        *guard = updated;
    }

    Ok(UiAutostartStatus::from(status))
}

#[tauri::command]
pub fn get_follow_game_launch_info(
    state: State<'_, AppState>,
) -> Result<FollowGameLaunchInfo, String> {
    let exe = platform_win::current_exe_path()
        .ok_or_else(|| "无法获取当前程序路径".to_string())?;
    let exe_path = exe.display().to_string();
    let command_line = format!(
        "{} --with-game",
        platform_win::build_autostart_command(&exe, true)
    );
    let escaped_exe = exe_path.replace('\'', "''");
    let script = format!(
        "Start-Process -FilePath '{escaped_exe}' -ArgumentList '--with-game','--silent' -WindowStyle Hidden"
    );
    let ipc_json_path = default_ipc_discovery_path().display().to_string();
    let (start_minimized, follow_game_launch_enabled) = state
        .config
        .read()
        .map(|cfg| (cfg.start_minimized, cfg.follow_game_launch))
        .map_err(|_| "配置锁已损坏".to_string())?;

    Ok(FollowGameLaunchInfo {
        exe_path,
        command_line,
        script,
        ipc_json_path,
        start_minimized,
        follow_game_launch_enabled,
    })
}

#[tauri::command]
pub async fn get_game_connection_status(
    state: State<'_, AppState>,
) -> Result<UiGameConnection, String> {
    let guard = state.ipc.lock().await;
    match guard.as_ref() {
        Some(handle) => {
            let snap = handle.activity();
            Ok(UiGameConnection {
                connected: snap.connected,
                last_seen_at: snap.last_seen_unix_ms.map(|ms| unix_secs_to_iso(ms / 1000)),
                client_user_agent: snap.client_user_agent,
                request_count: snap.request_count,
                ipc_running: true,
                ipc_url: Some(handle.url()),
            })
        }
        None => Ok(UiGameConnection {
            connected: false,
            last_seen_at: None,
            client_user_agent: None,
            request_count: 0,
            ipc_running: false,
            ipc_url: None,
        }),
    }
}

#[tauri::command]
pub async fn take_pending_navigation(
    state: State<'_, AppState>,
) -> Result<Option<UiFocusRequest>, String> {
    let mut guard = state
        .pending_navigation
        .lock()
        .map_err(|_| "导航状态锁已损坏".to_string())?;
    Ok(guard.take())
}

#[tauri::command]
pub async fn launch_companion_background(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    ensure_ipc_running(&app, &state).await?;
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    Ok(true)
}

#[tauri::command]
pub fn detect_game_layout(root_path: String) -> Result<UiGameLayout, String> {
    let layout = core_detect_game_layout(Path::new(&root_path)).map_err(|e| e.to_string())?;
    Ok(map_layout(layout))
}

#[tauri::command]
pub async fn launch_game(
    app: AppHandle,
    state: State<'_, AppState>,
    profile: UiLaunchProfile,
) -> Result<RunningGameInfo, String> {
    launch_game_inner(&app, &state, &profile).await
}

pub async fn launch_game_inner(
    app: &AppHandle,
    state: &AppState,
    profile: &UiLaunchProfile,
) -> Result<RunningGameInfo, String> {
    if current_running_game_info(state).running {
        return Err("游戏已在运行".to_string());
    }

    let cfg = state
        .config
        .read()
        .map_err(|_| "配置锁已损坏".to_string())?
        .clone();
    let inst = active_instance(&cfg)
        .ok_or_else(|| "尚未配置游戏目录，请先在设置页配置路径".to_string())?;
    let root = PathBuf::from(&inst.root_path);
    let exe_path = root.join(&inst.executable);
    let args = build_launch_args(&profile.to_core());
    let command_line = if args.is_empty() {
        inst.executable.clone()
    } else {
        format!("{} {}", inst.executable, args.join(" "))
    };

    let mut env: Vec<(String, String)> = Vec::new();
    if cfg.follow_game_launch {
        if let Err(err) = ensure_ipc_running(app, state).await {
            state.steam.record_log(
                "warn",
                "launch",
                format!("failed to ensure IPC server before launching game: {err}"),
            );
            persist_steam_logs_best_effort(state, &state.steam.logs());
            eprintln!("[opengmod-tools] 启动游戏前确保 IPC 服务失败: {err}");
        }
        let guard = state.ipc.lock().await;
        if let Some(handle) = guard.as_ref() {
            state.steam.record_log(
                "info",
                "launch",
                format!("injecting IPC env for game launch ({})", handle.url()),
            );
            persist_steam_logs_best_effort(state, &state.steam.logs());
            env.push(("OPGM_IPC_URL".to_string(), handle.url()));
            env.push((
                "OPGM_IPC_TOKEN".to_string(),
                handle.bearer_token().to_string(),
            ));
            if let Some(tools_exe) = platform_win::current_exe_path() {
                env.push((
                    "OPGM_TOOLS_EXE".to_string(),
                    tools_exe.display().to_string(),
                ));
            }
        }
    }

    let handle = state
        .process_launcher
        .launch(&ProcessSpec {
            program: exe_path,
            args,
            cwd: Some(root),
            env,
        })
        .map_err(|e| format!("启动游戏失败: {e}"))?;

    let started_at = now_iso();
    if let Ok(mut slot) = state.running_game.write() {
        *slot = Some(TrackedGame {
            pid: handle.pid,
            executable: inst.executable.clone(),
            started_at: started_at.clone(),
            started_instant: Instant::now(),
            command_line: command_line.clone(),
        });
    }

    Ok(RunningGameInfo {
        running: true,
        pid: Some(handle.pid),
        executable: Some(inst.executable),
        started_at: Some(started_at),
        elapsed_seconds: 0,
        command_line: Some(command_line),
    })
}

#[tauri::command]
pub fn stop_game(state: State<'_, AppState>) -> Result<bool, String> {
    let pid = state
        .running_game
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|t| t.pid))
        .or_else(|| {
            let extra = state
                .config
                .read()
                .ok()
                .and_then(|cfg| active_instance(&cfg))
                .map(|i| i.executable);
            WinProcessLauncher::find_running_game(extra.as_deref()).map(|(pid, _)| pid)
        });

    let Some(pid) = pid else {
        return Ok(false);
    };

    state
        .process_launcher
        .terminate(opengmod_core::platform::ProcessHandle { pid })
        .map_err(|e| format!("终止进程失败: {e}"))?;

    if let Ok(mut slot) = state.running_game.write() {
        *slot = None;
    }
    Ok(true)
}

#[tauri::command]
pub fn get_running_game(state: State<'_, AppState>) -> Result<RunningGameInfo, String> {
    Ok(current_running_game_info(&state))
}

#[tauri::command]
pub fn get_dxvk_conf(state: State<'_, AppState>) -> Result<UiDxvkConf, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let path = root.join("dxvk.conf");
    let cfg = read_dxvk_conf(&path).map_err(|e| e.to_string())?;
    let hud = cfg.get("dxvk.hud").map(ToOwned::to_owned);
    let hud_fps_enabled = hud
        .as_deref()
        .is_some_and(|v| v.to_ascii_lowercase().contains("fps"));
    Ok(UiDxvkConf {
        raw_content: format_dxvk_conf(&cfg),
        hud,
        hud_fps_enabled,
        file_path: path.to_string_lossy().into_owned(),
    })
}

#[tauri::command]
pub fn save_dxvk_conf(
    state: State<'_, AppState>,
    raw_content: String,
) -> Result<UiDxvkConf, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let path = root.join("dxvk.conf");
    let cfg = parse_dxvk_conf(&raw_content);
    write_dxvk_conf(&path, &cfg).map_err(|e| e.to_string())?;
    let hud = cfg.get("dxvk.hud").map(ToOwned::to_owned);
    let hud_fps_enabled = hud
        .as_deref()
        .is_some_and(|v| v.to_ascii_lowercase().contains("fps"));
    Ok(UiDxvkConf {
        raw_content: format_dxvk_conf(&cfg),
        hud,
        hud_fps_enabled,
        file_path: path.to_string_lossy().into_owned(),
    })
}

#[tauri::command]
pub fn open_path(path: String) -> Result<bool, String> {
    open_local_path(Path::new(&path))?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Addons / Mounts commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn scan_addons(state: State<'_, AppState>) -> Result<Vec<UiAddonEntry>, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let entries = scan_all_addons(&root, state.link_ops.as_ref()).map_err(|e| e.to_string())?;
    Ok(entries.iter().map(map_addon).collect())
}

#[tauri::command]
pub fn set_addon_enabled(
    state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> Result<SetAddonEnabledResult, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let entries = scan_all_addons(&root, state.link_ops.as_ref()).map_err(|e| e.to_string())?;
    let entry = entries
        .iter()
        .find(|e| e.id == id)
        .ok_or_else(|| format!("未找到插件: {id}"))?;
    core_set_addon_enabled(&root, entry, enabled).map_err(|e| e.to_string())?;
    let updated_file = match entry.source {
        AddonSource::LocalFolder | AddonSource::LocalGma => "garrysmod/addons_disabled.txt",
        AddonSource::ContentGarrysMod | AddonSource::ContentWorkshop => {
            "garrysmod/cfg/addonnomount.txt"
        }
    };
    Ok(SetAddonEnabledResult {
        id,
        enabled,
        updated_file: updated_file.to_string(),
    })
}

#[tauri::command]
pub fn detect_addon_conflicts(state: State<'_, AppState>) -> Result<UiConflictReport, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let entries = scan_all_addons(&root, state.link_ops.as_ref()).map_err(|e| e.to_string())?;
    let report = detect_conflicts(&entries);

    let broken_links = entries
        .iter()
        .filter(|e| e.broken_link)
        .map(map_addon)
        .collect();

    Ok(UiConflictReport {
        duplicate_workshop_ids: report
            .duplicate_workshop_ids
            .into_iter()
            .map(|d| UiDuplicateWorkshopConflict {
                workshop_id: d.workshop_id,
                addon_ids: d.addon_ids,
                paths: d
                    .paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
            })
            .collect(),
        broken_links,
        overlapping_paths: report
            .file_overlaps
            .into_iter()
            .map(|f| UiOverlappingPathConflict {
                relative_path: f.relative_path,
                addon_ids: f.addon_ids,
                addon_names: f.addon_names,
            })
            .collect(),
    })
}

#[tauri::command]
pub fn get_gma_info(path: String) -> Result<UiGmaInfo, String> {
    let info = read_gma_info(Path::new(&path)).map_err(|e| e.to_string())?;
    Ok(UiGmaInfo {
        path: info.path.to_string_lossy().into_owned(),
        version: info.format_version,
        steamid: info.steamid.to_string(),
        timestamp: info.timestamp,
        required_content: info.required_content,
        title: info.title,
        description: info
            .description_parsed
            .and_then(|d| d.description)
            .unwrap_or(info.description_raw),
        author: info.author,
        addon_version: info.addon_version,
        is_legacy_bin: info.is_legacy_bin,
        files: info
            .files
            .into_iter()
            .map(|f| UiGmaFileEntry {
                name: f.name,
                size: f.size,
                crc: f.crc,
            })
            .collect(),
    })
}

#[tauri::command]
pub fn get_mount_cfg(state: State<'_, AppState>) -> Result<UiMountCfg, String> {
    let (_, game_dir) = active_root_and_game_dir(&state)?;
    let path = game_dir.join("cfg").join("mount.cfg");
    let raw_content = if path.is_file() {
        std::fs::read_to_string(&path).unwrap_or_default()
    } else {
        String::new()
    };
    let pairs = read_mount_cfg(&path).map_err(|e| e.to_string())?;
    let entries = pairs
        .into_iter()
        .map(|(key, val)| UiMountCfgEntry {
            exists: Path::new(&val).is_dir(),
            key,
            path: val,
        })
        .collect();
    Ok(UiMountCfg {
        file_path: path.to_string_lossy().into_owned(),
        entries,
        raw_content,
    })
}

#[tauri::command]
pub fn save_mount_cfg(
    state: State<'_, AppState>,
    entries: Vec<UiMountCfgEntry>,
) -> Result<UiMountCfg, String> {
    let (_, game_dir) = active_root_and_game_dir(&state)?;
    let path = game_dir.join("cfg").join("mount.cfg");
    let pairs: Vec<(String, String)> = entries
        .into_iter()
        .map(|e| (e.key.trim().to_string(), e.path.trim().to_string()))
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect();
    write_mount_cfg(&path, &pairs).map_err(|e| e.to_string())?;
    get_mount_cfg(state)
}

#[tauri::command]
pub fn create_workshop_junction(
    state: State<'_, AppState>,
    workshop_id: String,
    source_path: String,
) -> Result<JunctionResult, String> {
    let trimmed_id = workshop_id.trim();
    if trimmed_id.is_empty() || !trimmed_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("无效的创意工坊 ID，必须为纯数字".to_string());
    }
    let src = PathBuf::from(source_path.trim());
    if !src.is_dir() {
        return Err(format!("源目录不存在或不是文件夹: {}", src.display()));
    }

    let (root, _) = active_root_and_game_dir(&state)?;
    let target = workshop_content_dir(&root).join(trimmed_id);

    state
        .link_ops
        .create_link(&target, &src)
        .map_err(|e| format!("创建目录链接失败: {e}"))?;

    Ok(JunctionResult {
        workshop_id: trimmed_id.to_string(),
        source_path: src.to_string_lossy().into_owned(),
        target_path: target.to_string_lossy().into_owned(),
        created: true,
        message: "已成功创建目录链接，可在插件管理页面查看".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Logs / Crash Dump commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_log_files(state: State<'_, AppState>) -> Result<Vec<UiLogFileInfo>, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let files = core_list_log_files(&root);
    Ok(files
        .into_iter()
        .map(|f| UiLogFileInfo {
            id: format!("{}:{}", map_log_kind(f.kind), f.name),
            name: f.name,
            path: f.path.to_string_lossy().into_owned(),
            kind: map_log_kind(f.kind).to_string(),
            size_bytes: f.size_bytes,
            modified_at: f.modified_unix_secs.map(unix_secs_to_iso),
        })
        .collect())
}

#[tauri::command]
pub fn read_log_tail(
    path: String,
    max_bytes: Option<u64>,
    offset: Option<u64>,
) -> Result<UiLogChunk, String> {
    let chunk = core_read_log_tail(Path::new(&path), max_bytes.unwrap_or(65_536), offset)
        .map_err(|e| e.to_string())?;
    Ok(UiLogChunk {
        path: chunk.path.to_string_lossy().into_owned(),
        content: chunk.content,
        next_offset: chunk.offset,
        total_bytes: chunk.file_size,
        truncated: chunk.truncated,
    })
}

#[tauri::command]
pub fn get_lua_errors(state: State<'_, AppState>) -> Result<Vec<UiLuaErrorGroup>, String> {
    let (_, game_dir) = active_root_and_game_dir(&state)?;
    let path = game_dir.join("lua_errors_server.txt");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let groups = parse_lua_errors(&text);
    Ok(groups
        .into_iter()
        .map(|g| UiLuaErrorGroup {
            signature: g.signature,
            message: g.message,
            count: g.count,
            realm: "Server".to_string(),
            addon_hint: g.addon_hint,
            last_line: Some(g.last_seen_line),
            stack_trace: g.stack_trace,
        })
        .collect())
}

#[tauri::command]
pub fn get_dxvk_summary(state: State<'_, AppState>) -> Result<UiDxvkSummary, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let path = root.join("hl2_launcher_d3d9.log");
    if !path.is_file() {
        return Ok(UiDxvkSummary {
            version: None,
            arch: None,
            gpu: None,
            driver: None,
            vulkan_api: None,
            warnings: Vec::new(),
        });
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let s = parse_dxvk_summary(&text);
    Ok(UiDxvkSummary {
        version: s.version,
        arch: s.arch,
        gpu: s.gpu,
        driver: s.driver,
        vulkan_api: s.api,
        warnings: s.warnings,
    })
}

#[tauri::command]
pub fn scan_crash_dumps(state: State<'_, AppState>) -> Result<Vec<UiCrashDumpEntry>, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let temp_dir = std::env::temp_dir();
    let dumps = core_scan_crash_dumps(&root, Some(&temp_dir));
    Ok(dumps
        .into_iter()
        .map(|d| UiCrashDumpEntry {
            name: d.name,
            path: d.path.to_string_lossy().into_owned(),
            size_bytes: d.size_bytes,
            modified_at: d.modified_unix_secs.map(unix_secs_to_iso),
            source: d.source,
        })
        .collect())
}

fn format_minidump_report(report: &MinidumpReport) -> (String, String) {
    let mut lines = Vec::new();
    lines.push(format!("转储文件: {}", report.path.display()));
    lines.push(format!("大小: {} 字节", report.size_bytes));
    lines.push(format!("架构: {}", report.arch));
    if let Some(os) = &report.os_version {
        lines.push(format!("系统版本: {os}"));
    }
    lines.push(format!(
        "流数量: {} | 模块数量: {}",
        report.stream_count, report.module_count
    ));
    if report.timestamp_epoch > 0 {
        lines.push(format!("时间戳: {}", unix_secs_to_iso(report.timestamp_epoch)));
    }

    let summary = if let Some(exc) = &report.exception {
        lines.push(format!(
            "异常: {} (0x{:08X}), 线程 {}",
            exc.code_name, exc.code, exc.thread_id
        ));
        lines.push(format!("异常地址: 0x{:016X}", exc.address));
        match (&exc.fault_module, exc.fault_offset) {
            (Some(module), Some(offset)) => {
                lines.push(format!("故障模块: {module} + 0x{offset:X}"));
                format!("{} (0x{:08X}) @ {}+0x{:X}", exc.code_name, exc.code, module, offset)
            }
            _ => format!("{} (0x{:08X}) @ 0x{:X}", exc.code_name, exc.code, exc.address),
        }
    } else {
        format!("已解析 {} 架构转储，共 {} 个模块（未包含异常流）", report.arch, report.module_count)
    };

    if !report.modules.is_empty() {
        lines.push(String::new());
        lines.push("已加载模块 (最多展示前 40 个):".to_string());
        for m in report.modules.iter().take(40) {
            lines.push(format!(
                "  0x{:016X}  (size 0x{:X})  {}",
                m.base_addr, m.size, m.name
            ));
        }
    }

    (summary, lines.join("\n"))
}

#[tauri::command]
pub fn analyze_crash_dump(path: String) -> Result<CrashDumpAnalysis, String> {
    let dump_path = PathBuf::from(&path);
    if !dump_path.is_file() {
        return Err(format!("崩溃转储文件不存在: {}", dump_path.display()));
    }

    match analyze_minidump(&dump_path) {
        Ok(report) => {
            let (summary, output) = format_minidump_report(&report);
            let ui_report = UiMinidumpReport {
                path: report.path.to_string_lossy().into_owned(),
                size_bytes: report.size_bytes,
                arch: report.arch,
                timestamp_epoch: report.timestamp_epoch,
                stream_count: report.stream_count,
                os_version: report.os_version,
                exception: report.exception.map(|e| UiMinidumpException {
                    thread_id: e.thread_id,
                    code: e.code,
                    code_name: e.code_name,
                    address: e.address,
                    fault_module: e.fault_module,
                    fault_offset: e.fault_offset,
                }),
                module_count: report.module_count,
                modules: report
                    .modules
                    .into_iter()
                    .map(|m| UiMinidumpModule {
                        name: m.name,
                        base_addr: m.base_addr,
                        size: m.size,
                    })
                    .collect(),
            };
            Ok(CrashDumpAnalysis {
                dump_path: path,
                ok: true,
                summary,
                output,
                report: Some(ui_report),
            })
        }
        Err(err) => Ok(CrashDumpAnalysis {
            dump_path: path,
            ok: false,
            summary: format!("内置 Minidump 解析失败: {err}"),
            output: err.to_string(),
            report: None,
        }),
    }
}

// ---------------------------------------------------------------------------
// Steam Service commands (strictly account-gated!)
// ---------------------------------------------------------------------------

fn map_steam_log(entry: SteamLogEntry) -> UiSteamLogEntry {
    UiSteamLogEntry {
        ts_epoch_ms: entry.ts_epoch_ms,
        level: entry.level,
        scope: entry.scope,
        message: entry.message,
    }
}

pub(crate) fn persist_steam_logs_best_effort(state: &AppState, logs: &[SteamLogEntry]) {
    let Some(dir) = state.config_path.parent() else {
        return;
    };
    let log_path = dir.join("steam.log");
    let mut text = String::new();
    for e in logs {
        let secs = e.ts_epoch_ms / 1000;
        let ms = e.ts_epoch_ms % 1000;
        text.push_str(&format!(
            "{}.{:03} [{}] [{}] {}\n",
            unix_secs_to_iso(secs).trim_end_matches('Z'),
            ms,
            e.level.to_ascii_uppercase(),
            e.scope,
            e.message
        ));
    }
    let _ = std::fs::write(&log_path, text.as_bytes());
}

#[tauri::command]
pub fn steam_get_status(state: State<'_, AppState>) -> Result<SteamStatusResponse, String> {
    Ok(build_steam_status(&state))
}

#[tauri::command]
pub fn steam_get_logs(state: State<'_, AppState>) -> Result<Vec<UiSteamLogEntry>, String> {
    let logs = state.steam.logs();
    persist_steam_logs_best_effort(&state, &logs);
    Ok(logs.into_iter().map(map_steam_log).collect())
}

pub(crate) fn emit_steam_status(app: &AppHandle, state: &AppState) -> SteamStatusResponse {
    let status = build_steam_status(state);
    let _ = app.emit("ogm://steam-status", &status);
    status
}

#[tauri::command]
pub async fn steam_login_password(
    app: AppHandle,
    state: State<'_, AppState>,
    account: String,
    password: String,
    _remember: bool,
) -> Result<SteamStatusResponse, String> {
    // Plaintext passwords are never persisted regardless of `remember`.
    // Only refresh tokens issued by a configured CM backend reach WinTokenStorage.
    let res = state
        .steam
        .login_password(&account, &password)
        .await
        .map_err(format_steam_error);
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    let status = emit_steam_status(&app, &state);
    res?;
    Ok(status)
}

#[tauri::command]
pub async fn steam_start_qr_login(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SteamStatusResponse, String> {
    let challenge = match state.steam.start_qr_login().await {
        Ok(c) => c,
        Err(err) => {
            persist_steam_logs_best_effort(&state, &state.steam.logs());
            emit_steam_status(&app, &state);
            return Err(format_steam_error(err));
        }
    };
    if let Ok(mut slot) = state.qr_challenge_id.write() {
        *slot = Some(challenge.challenge_id);
    }
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    Ok(emit_steam_status(&app, &state))
}

#[tauri::command]
pub async fn steam_poll_qr_login(
    app: AppHandle,
    state: State<'_, AppState>,
    challenge_id: Option<String>,
) -> Result<SteamStatusResponse, String> {
    let cid = challenge_id
        .filter(|s| !s.trim().is_empty())
        .or_else(|| state.qr_challenge_id.read().ok().and_then(|g| g.clone()))
        .ok_or_else(|| "当前没有活跃的二维码登录会话".to_string())?;
    let next = match state.steam.poll_qr_login(&cid).await {
        Ok(n) => n,
        Err(err) => {
            let logs = state.steam.logs();
            persist_steam_logs_best_effort(&state, &logs);
            emit_steam_status(&app, &state);
            return Err(format_steam_error(err));
        }
    };
    if !matches!(next, SteamAuthState::AwaitingQr { .. }) {
        if let Ok(mut slot) = state.qr_challenge_id.write() {
            *slot = None;
        }
    }
    let logs = state.steam.logs();
    persist_steam_logs_best_effort(&state, &logs);
    Ok(emit_steam_status(&app, &state))
}

#[tauri::command]
pub async fn steam_submit_guard(
    app: AppHandle,
    state: State<'_, AppState>,
    _kind: String,
    code: String,
) -> Result<SteamStatusResponse, String> {
    let res = state
        .steam
        .submit_steam_guard(&code)
        .await
        .map_err(format_steam_error);
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    let status = emit_steam_status(&app, &state);
    res?;
    Ok(status)
}

#[tauri::command]
pub async fn steam_logout(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SteamStatusResponse, String> {
    state.steam.logout().await.map_err(format_steam_error)?;
    if let Ok(mut slot) = state.qr_challenge_id.write() {
        *slot = None;
    }
    if let Ok(mut synced) = state.profile_vdf_synced.write() {
        *synced = false;
    }
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    Ok(emit_steam_status(&app, &state))
}

#[tauri::command]
pub fn steam_get_profile(state: State<'_, AppState>) -> Result<UiPlayerProfile, String> {
    let session = state.steam.get_profile().map_err(format_steam_error)?;
    Ok(UiPlayerProfile {
        steamid64: session.steamid64.clone(),
        personaname: session.personaname,
        avatar_file: Some(format!("hl2sb_steam_avatar_{}.jpg", session.steamid64)),
        avatar_url: session.avatar_url,
        avatar_data_url: None,
        owns_gmod: session.owns_gmod,
        synced_at: None,
    })
}

#[tauri::command]
pub async fn steam_sync_profile_vdf(
    state: State<'_, AppState>,
) -> Result<SyncProfileVdfResult, String> {
    let (_, game_dir) = active_root_and_game_dir(&state)?;
    let path = state
        .steam
        .sync_profile_vdf(&game_dir)
        .await
        .map_err(format_steam_error)?;
    if let Ok(mut synced) = state.profile_vdf_synced.write() {
        *synced = true;
    }
    Ok(SyncProfileVdfResult {
        path: Some(path.to_string_lossy().into_owned()),
        synced: true,
    })
}

#[tauri::command]
pub fn steam_parse_workshop_input(
    state: State<'_, AppState>,
    input: String,
) -> Result<Vec<String>, String> {
    Ok(state
        .steam
        .parse_workshop_input(&input)
        .into_iter()
        .map(|id| id.to_string())
        .collect())
}

#[tauri::command]
pub async fn steam_browse_workshop(
    state: State<'_, AppState>,
    query: UiWorkshopBrowseQuery,
) -> Result<UiWorkshopBrowseResult, String> {
    let steam_query = WorkshopBrowseQuery {
        search_text: query.search_text,
        sort: query.sort,
        tag: query.tag,
        page: query.page,
        days: query.days,
        tags: Vec::new(),
    };
    let res = match state.steam.browse_workshop(&steam_query).await {
        Ok(r) => r,
        Err(err) => {
            let logs = state.steam.logs();
            persist_steam_logs_best_effort(&state, &logs);
            return Err(format_steam_error(err));
        }
    };
    let logs = state.steam.logs();
    persist_steam_logs_best_effort(&state, &logs);
    Ok(UiWorkshopBrowseResult {
        page: res.page,
        total_pages: res.total_pages,
        total_items: res.total_items,
        items: res
            .items
            .into_iter()
            .map(|item| UiWorkshopBrowseItem {
                id: item.id.to_string(),
                title: item.title,
                author: item.author,
                author_url: item.author_url,
                preview_url: item.preview_url,
                rating_image_url: item.rating_image_url,
                rating_stars: item.rating_stars,
                file_url: item.file_url,
            })
            .collect(),
        source_url: res.source_url,
    })
}

#[tauri::command]
pub async fn steam_get_workshop_info(
    state: State<'_, AppState>,
    published_file_id: String,
) -> Result<UiWorkshopItem, String> {
    let id = published_file_id
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("无效的工坊 ID: {published_file_id}"))?;
    let item = state
        .steam
        .get_workshop_info(id)
        .await
        .map_err(format_steam_error)?;

    let already_mounted = active_root_and_game_dir(&state)
        .ok()
        .and_then(|(root, _)| scan_all_addons(&root, state.link_ops.as_ref()).ok())
        .is_some_and(|list| {
            let id_s = item.published_file_id.to_string();
            list.iter()
                .any(|a| a.workshop_id.as_deref() == Some(id_s.as_str()))
        });

    Ok(UiWorkshopItem {
        published_file_id: item.published_file_id.to_string(),
        title: item.title,
        author: item
            .creator_steamid64
            .clone()
            .unwrap_or_else(|| "未知作者".to_string()),
        author_steamid: item.creator_steamid64,
        description: item.description,
        file_size: item.file_size,
        tags: item.tags,
        required_ids: item
            .required_items
            .into_iter()
            .map(|r| r.to_string())
            .collect(),
        preview_url: item.preview_url,
        time_updated: item.time_updated,
        subscriptions: None,
        already_mounted,
    })
}

#[tauri::command]
pub async fn steam_get_collection_info(
    state: State<'_, AppState>,
    collection_id: String,
) -> Result<UiWorkshopCollection, String> {
    let id = collection_id
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("无效的合集 ID: {collection_id}"))?;
    let col = state
        .steam
        .get_collection_info(id)
        .await
        .map_err(format_steam_error)?;

    let items = col
        .children
        .into_iter()
        .map(|cid| UiWorkshopItem {
            published_file_id: cid.to_string(),
            title: format!("工坊项目 #{cid}"),
            author: String::new(),
            author_steamid: None,
            description: String::new(),
            file_size: 0,
            tags: Vec::new(),
            required_ids: Vec::new(),
            preview_url: None,
            time_updated: None,
            subscriptions: None,
            already_mounted: false,
        })
        .collect();

    Ok(UiWorkshopCollection {
        collection_id: col.published_file_id.to_string(),
        title: col.title,
        description: col.description,
        items,
    })
}

/// Directory that holds Workshop item folders: `<root>/content/workshop/<appid>`.
fn workshop_content_dir(root: &Path) -> PathBuf {
    root.join("content")
        .join("workshop")
        .join(GARRYSMOD_APP_ID.to_string())
}

#[tauri::command]
pub async fn steam_enqueue_download(
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<Vec<UiDownloadTask>, String> {
    let (root, _) = active_root_and_game_dir(&state)?;
    let out_base = workshop_content_dir(&root);
    let mut created = Vec::new();
    for raw_id in ids {
        let id = raw_id
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("无效的工坊 ID: {raw_id}"))?;
        let task = state
            .steam
            .enqueue_download(id, None, out_base.join(id.to_string()))
            .map_err(format_steam_error)?;
        created.push(map_download_task(task));
    }
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    Ok(created)
}

#[tauri::command]
pub fn steam_list_downloads(state: State<'_, AppState>) -> Result<Vec<UiDownloadTask>, String> {
    Ok(state
        .steam
        .list_downloads()
        .into_iter()
        .map(map_download_task)
        .collect())
}

#[tauri::command]
pub fn steam_cancel_download(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<Vec<UiDownloadTask>, String> {
    state
        .steam
        .cancel_download(&task_id)
        .map_err(format_steam_error)?;
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    Ok(state
        .steam
        .list_downloads()
        .into_iter()
        .map(map_download_task)
        .collect())
}

fn safe_delete_workshop_dir(
    game_root: &Path,
    target: &Path,
    workshop_id: u64,
    link_ops: &dyn FileLinkOps,
) -> Result<(), String> {
    if !target.exists() {
        return Ok(());
    }
    if link_ops.is_link(target).unwrap_or(false) {
        return Err("拒绝删除符号链接或目录联接目标".to_string());
    }
    let dir_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let expected_name = workshop_id.to_string();
    if dir_name.is_empty()
        || !dir_name.bytes().all(|b| b.is_ascii_digit())
        || dir_name != expected_name
    {
        return Err(format!("拒绝删除非工坊数字目录: {}", target.display()));
    }
    let content_root = game_root.join("content");
    let canon_content = std::fs::canonicalize(&content_root)
        .map_err(|e| format!("无法定位 content 目录: {e}"))?;
    let canon_target = std::fs::canonicalize(target)
        .map_err(|e| format!("无法解析目标目录: {e}"))?;
    if !canon_target.starts_with(&canon_content) || canon_target == canon_content {
        return Err("拒绝删除游戏 content/ 目录以外的路径".to_string());
    }
    if !canon_target.is_dir() {
        return Err("目标不是目录".to_string());
    }
    std::fs::remove_dir_all(&canon_target).map_err(|e| format!("清理文件失败: {e}"))
}

#[tauri::command]
pub fn steam_remove_download(
    state: State<'_, AppState>,
    task_id: String,
    delete_files: bool,
) -> Result<Vec<UiDownloadTask>, String> {
    let removed = state
        .steam
        .remove_download(&task_id)
        .map_err(format_steam_error)?;
    if delete_files {
        let (root, _) = active_root_and_game_dir(&state)?;
        let target = PathBuf::from(&removed.output_dir);
        safe_delete_workshop_dir(&root, &target, removed.workshop_id, state.link_ops.as_ref())?;
    }
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    Ok(state
        .steam
        .list_downloads()
        .into_iter()
        .map(map_download_task)
        .collect())
}

#[tauri::command]
pub fn steam_clear_finished_downloads(
    state: State<'_, AppState>,
) -> Result<Vec<UiDownloadTask>, String> {
    state.steam.clear_finished_downloads();
    Ok(state
        .steam
        .list_downloads()
        .into_iter()
        .map(map_download_task)
        .collect())
}

#[tauri::command]
pub async fn steam_retry_download(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<Vec<UiDownloadTask>, String> {
    state
        .steam
        .retry_download(&task_id)
        .map_err(format_steam_error)?;
    persist_steam_logs_best_effort(&state, &state.steam.logs());
    Ok(state
        .steam
        .list_downloads()
        .into_iter()
        .map(map_download_task)
        .collect())
}

#[tauri::command]
pub async fn steam_query_servers(
    state: State<'_, AppState>,
    filter: UiServerQueryFilter,
) -> Result<Vec<UiServerEntry>, String> {
    let query = SteamServerQueryFilter {
        app_id: None,
        map: filter.map,
        gamemode: filter.gamemode,
        search: filter.search,
        max_players: None,
        not_empty: filter.not_empty.unwrap_or(false),
        not_full: false,
        secure_only: match filter.non_vac_only {
            Some(true) => Some(false),
            _ => None,
        },
        limit: Some(100),
    };
    let servers = state
        .steam
        .query_servers(&query)
        .await
        .map_err(format_steam_error)?;
    Ok(servers
        .into_iter()
        .map(|s| UiServerEntry {
            addr: s.addr,
            name: s.name,
            map: s.map,
            gamemode: s.gamemode.unwrap_or_default(),
            players: s.players,
            max_players: s.max_players,
            ping_ms: s.ping_ms.unwrap_or(0),
            vac_secured: s.vac_secured,
            password_protected: false,
            joinable: s.joinable_without_vac,
            reason: (!s.joinable_without_vac)
                .then(|| "VAC 保护服不可直接加入".to_string()),
        })
        .collect())
}

#[tauri::command]
pub async fn steam_request_auth_ticket(
    state: State<'_, AppState>,
    _server_addr: Option<String>,
) -> Result<UiAuthTicketResult, String> {
    let res = state
        .steam
        .request_auth_ticket(None)
        .await
        .map_err(format_steam_error)?;
    Ok(UiAuthTicketResult {
        supported: res.granted,
        vac_supported: VAC_SUPPORTED,
        owns_gmod: res.owns_app,
        ticket_hex: res.ticket_hex,
        reason: res.reason,
    })
}

#[tauri::command]
pub async fn steam_ipc_status(state: State<'_, AppState>) -> Result<UiIpcStatus, String> {
    Ok(build_ipc_status(&state).await)
}

#[tauri::command]
pub async fn steam_ipc_toggle(
    app: AppHandle,
    state: State<'_, AppState>,
    enable: bool,
) -> Result<UiIpcStatus, String> {
    if enable {
        ensure_ipc_running(&app, &state).await?;
    } else {
        crate::stop_ipc_and_cleanup(&state).await;
    }
    Ok(build_ipc_status(&state).await)
}
