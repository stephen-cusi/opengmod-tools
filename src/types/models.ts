/**
 * OpenGMod Tools shared DTO models.
 *
 * Field casing convention: snake_case across all Tauri IPC payloads
 * to match Rust serde defaults in opengmod-core and opengmod-steam.
 */

export type NavPage =
  | "dashboard"
  | "launch"
  | "steam"
  | "workshop"
  | "addons"
  | "logs"
  | "settings";

export type ThemeMode = "system" | "dark" | "light";

export type ProxyMode = "system" | "custom" | "direct";

export interface ProxyTestResult {
  ok: boolean;
  status: number | null;
  latency_ms: number;
  effective_proxy: string | null;
  error: string | null;
}

export type BinaryArch = "AMD64" | "ARM64" | "X86" | "ELF" | "Unknown";

export interface GameInstance {
  id: string;
  name: string;
  root_path: string;
  game_dir: string;
  executable: string;
  platform: string;
}

export interface LaunchProfile {
  id: string;
  name: string;
  branch: string;
  windowed: boolean;
  noborder: boolean;
  width: number | null;
  height: number | null;
  novid: boolean;
  console: boolean;
  condebug: boolean;
  nocrashdialog: boolean;
  nosteam: boolean;
  insecure: boolean;
  nomouse: boolean;
  nojoy: boolean;
  nosound: boolean;
  map: string;
  mat_picmip: number | null;
  extra_args: string;
}

export interface AppConfig {
  active_instance_id: string;
  active_profile_id: string;
  instances: GameInstance[];
  profiles: LaunchProfile[];
  steam_install_path: string | null;
  theme: ThemeMode;
  developer_mode: boolean;
  ipc_auto_start: boolean;
  close_to_tray: boolean;
  start_minimized: boolean;
  auto_start_on_boot: boolean;
  auto_focus_on_request: boolean;
  follow_game_launch: boolean;
  proxy_mode?: ProxyMode;
  proxy_url?: string | null;
}

export interface AutostartStatus {
  supported: boolean;
  enabled: boolean;
  registered_command: string | null;
  current_exe: string | null;
  exe_matches: boolean;
}

export interface GameConnectionStatus {
  connected: boolean;
  last_seen_at: string | null;
  client_user_agent: string | null;
  request_count: number;
  ipc_running: boolean;
  ipc_url: string | null;
}

export interface FollowGameLaunchInfo {
  exe_path: string;
  command_line: string;
  script: string;
  ipc_json_path: string;
  start_minimized: boolean;
  follow_game_launch_enabled: boolean;
}

export interface NavigatePayload {
  tab: NavPage | null;
  workshop_id: string | null;
}

export interface GameLayout {
  root_path: string;
  game_dir: string;
  executable: string | null;
  arch: BinaryArch;
  has_gameinfo: boolean;
  has_dxvk_conf: boolean;
  maps: string[];
  available_executables: string[];
}

export interface RunningGameInfo {
  running: boolean;
  pid: number | null;
  executable: string | null;
  started_at: string | null;
  elapsed_seconds: number;
  command_line: string | null;
}

export interface DxvkConf {
  raw_content: string;
  hud: string | null;
  hud_fps_enabled: boolean;
  file_path: string;
}

export type AddonSource =
  | "LocalFolder"
  | "LocalGma"
  | "ContentGarrysMod"
  | "ContentWorkshop";

export interface AddonEntry {
  id: string;
  name: string;
  source: AddonSource;
  path: string;
  workshop_id: string | null;
  enabled: boolean;
  is_link: boolean;
  link_target: string | null;
  broken_link: boolean;
  size_bytes: number;
  gma_path: string | null;
  is_legacy_bin: boolean;
  file_count: number | null;
  author: string | null;
  description: string | null;
}

export interface GmaFileEntry {
  name: string;
  size: number;
  crc: number;
}

export interface GmaInfo {
  path: string;
  version: number;
  steamid: string;
  timestamp: number;
  required_content: string[];
  title: string;
  description: string;
  author: string;
  addon_version: number;
  is_legacy_bin: boolean;
  files: GmaFileEntry[];
}

export interface DuplicateWorkshopConflict {
  workshop_id: string;
  addon_ids: string[];
  paths: string[];
}

export interface OverlappingPathConflict {
  relative_path: string;
  addon_ids: string[];
  addon_names: string[];
}

export interface ConflictReport {
  duplicate_workshop_ids: DuplicateWorkshopConflict[];
  broken_links: AddonEntry[];
  overlapping_paths: OverlappingPathConflict[];
}

export interface MountCfgEntry {
  key: string;
  path: string;
  exists: boolean;
}

export interface MountCfg {
  file_path: string;
  entries: MountCfgEntry[];
  raw_content: string;
}

export type LogSourceKind =
  | "Engine"
  | "Chromium"
  | "Dxvk"
  | "LuaErrorsServer"
  | "ServerLog";

export interface LogFileInfo {
  id: string;
  name: string;
  path: string;
  kind: LogSourceKind;
  size_bytes: number;
  modified_at: string | null;
}

export interface LogChunk {
  path: string;
  content: string;
  next_offset: number;
  total_bytes: number;
  truncated: boolean;
}

export interface LuaErrorGroup {
  signature: string;
  message: string;
  count: number;
  realm: string;
  addon_hint: string | null;
  last_line: number | null;
  stack_trace: string[];
}

export interface DxvkSummary {
  version: string | null;
  arch: string | null;
  gpu: string | null;
  driver: string | null;
  vulkan_api: string | null;
  warnings: string[];
}

export interface CrashDumpEntry {
  name: string;
  path: string;
  size_bytes: number;
  modified_at: string | null;
  source: string;
}

export interface MinidumpModule {
  name: string;
  base_addr: number | string;
  size: number;
}

export interface MinidumpException {
  thread_id: number;
  code: number;
  code_name: string;
  address: number | string;
  fault_module: string | null;
  fault_offset: number | string | null;
}

export interface MinidumpReport {
  path: string;
  size_bytes: number;
  arch: string;
  timestamp_epoch: number | null;
  stream_count: number;
  os_version: string | null;
  exception: MinidumpException | null;
  module_count: number;
  modules: MinidumpModule[];
}

export interface CrashDumpAnalysis {
  dump_path: string;
  ok: boolean;
  summary: string;
  output: string;
  report?: MinidumpReport | null;
}

export type SteamGuardKind = "Email" | "Totp" | "DeviceConfirmation";

export interface AccountSession {
  steamid64: string;
  account_name: string;
  personaname: string;
  avatar_url: string | null;
  owns_gmod: boolean | null;
  vac_supported: boolean;
}

export type AuthState =
  | { state: "LoggedOut" }
  | { state: "Connecting" }
  | { state: "AwaitingQr"; challenge_url: string; challenge_id?: string | null }
  | { state: "AwaitingSteamGuard"; kind: SteamGuardKind; hint: string | null }
  | { state: "LoggedIn"; session: AccountSession };

export interface SteamStatusResponse {
  auth: AuthState;
  logged_in: boolean;
  vac_supported: boolean;
  vac_reason: string;
  profile_vdf_path: string | null;
  profile_vdf_synced: boolean;
}

export interface PlayerProfile {
  steamid64: string;
  personaname: string;
  avatar_file: string | null;
  avatar_url: string | null;
  avatar_data_url: string | null;
  owns_gmod: boolean | null;
  synced_at: string | null;
}

export type WorkshopBrowseSort =
  | "trend"
  | "mostpopular"
  | "mostrecent"
  | "toprated"
  | "mostsubscribed";

export interface WorkshopBrowseQuery {
  search_text: string | null;
  sort: WorkshopBrowseSort;
  tag: string | null;
  page: number;
  days: number | null;
}

export interface WorkshopBrowseItem {
  id: string;
  title: string;
  author: string;
  author_url: string | null;
  preview_url: string | null;
  rating_image_url: string | null;
  rating_stars: number | null;
  file_url: string;
}

export interface WorkshopBrowseResult {
  page: number;
  total_pages: number | null;
  total_items: number | null;
  items: WorkshopBrowseItem[];
  source_url: string;
}

export interface WorkshopItem {
  published_file_id: string;
  title: string;
  author: string;
  author_steamid: string | null;
  description: string;
  file_size: number;
  tags: string[];
  required_ids: string[];
  preview_url: string | null;
  time_updated: number | null;
  subscriptions: number | null;
  already_mounted: boolean;
}

export interface WorkshopCollection {
  collection_id: string;
  title: string;
  description: string;
  items: WorkshopItem[];
}

export type DownloadStatus =
  | "Queued"
  | "FetchingMetadata"
  | "Downloading"
  | "Extracting"
  | "Completed"
  | "Failed"
  | "Cancelled";

export interface DownloadTask {
  id: string;
  published_file_id: string;
  title: string;
  status: DownloadStatus;
  progress: number;
  downloaded_bytes: number;
  total_bytes: number;
  target_path: string | null;
  error: string | null;
  created_at: string;
}

export interface ServerEntry {
  addr: string;
  name: string;
  map: string;
  gamemode: string;
  players: number;
  max_players: number;
  ping_ms: number;
  vac_secured: boolean;
  password_protected: boolean;
  joinable: boolean;
  reason: string | null;
}

export interface ServerQueryFilter {
  map?: string;
  gamemode?: string;
  non_vac_only?: boolean;
  not_empty?: boolean;
  search?: string;
}

export interface AuthTicketResult {
  supported: boolean;
  vac_supported: boolean;
  owns_gmod: boolean | null;
  ticket_hex: string | null;
  reason: string;
}

export interface UiSteamLogEntry {
  ts_epoch_ms: number;
  level: string;
  scope: string;
  message: string;
}

export interface IpcStatus {
  running: boolean;
  bind_addr: string | null;
  port: number | null;
  token_preview: string | null;
  vac_supported: boolean;
  logged_in: boolean;
  endpoints: string[];
}

export interface AppStateSummary {
  version: string;
  config: AppConfig;
  layout: GameLayout | null;
  running_game: RunningGameInfo;
  steam_status: SteamStatusResponse;
  ipc_status: IpcStatus;
  addon_count: number;
  enabled_addon_count: number;
  workshop_count: number;
  lua_error_count: number;
  crash_dump_count: number;
  platform: string;
}

export interface SetAddonEnabledResult {
  id: string;
  enabled: boolean;
  updated_file: string;
}

export interface JunctionResult {
  workshop_id: string;
  source_path: string;
  target_path: string;
  created: boolean;
  message: string;
}
