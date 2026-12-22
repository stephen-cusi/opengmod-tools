import { invoke } from "@tauri-apps/api/core";
import type {
  AddonEntry,
  AppConfig,
  AppStateSummary,
  AuthTicketResult,
  AutostartStatus,
  ConflictReport,
  CrashDumpAnalysis,
  CrashDumpEntry,
  DownloadTask,
  DxvkConf,
  DxvkSummary,
  FollowGameLaunchInfo,
  GameConnectionStatus,
  GameLayout,
  GmaInfo,
  IpcStatus,
  JunctionResult,
  LaunchProfile,
  LogChunk,
  LogFileInfo,
  LuaErrorGroup,
  MountCfg,
  MountCfgEntry,
  NavigatePayload,
  PlayerProfile,
  ProxyTestResult,
  RunningGameInfo,
  ServerEntry,
  ServerQueryFilter,
  SetAddonEnabledResult,
  SteamGuardKind,
  SteamStatusResponse,
  UiSteamLogEntry,
  WorkshopBrowseQuery,
  WorkshopBrowseResult,
  WorkshopCollection,
  WorkshopItem,
} from "../types/models";
import {
  MOCK_ADDONS,
  MOCK_COLLECTION,
  MOCK_CONFIG,
  MOCK_CONFLICTS,
  MOCK_CRASH_DUMPS,
  MOCK_DXVK_CONF,
  MOCK_DXVK_SUMMARY,
  MOCK_GMA_INFO,
  MOCK_LAYOUT,
  MOCK_LOG_CONTENTS,
  MOCK_LOG_FILES,
  MOCK_LUA_ERRORS,
  MOCK_MOUNT_CFG,
  MOCK_SERVERS,
  MOCK_WORKSHOP_BROWSE_ITEMS,
  MOCK_WORKSHOP_ITEMS,
} from "./mockData";
import { buildFullCommandLine } from "../utils/format";

export function isTauri(): boolean {
  if (typeof window === "undefined") return false;
  const w = window as unknown as Record<string, unknown>;
  return Boolean(w.__TAURI_INTERNALS__ || w.__TAURI__);
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// ---------------------------------------------------------------------------
// In-memory state for plain-browser preview mode (never faking real Steam ops)
// ---------------------------------------------------------------------------

interface PreviewState {
  config: AppConfig;
  dxvk: DxvkConf;
  addons: AddonEntry[];
  mountCfg: MountCfg;
  runningGame: RunningGameInfo;
  loggedIn: boolean;
  steamStatus: SteamStatusResponse;
  profile: PlayerProfile | null;
  ipc: IpcStatus;
  autostart: AutostartStatus;
  gameConnection: GameConnectionStatus;
  downloads: DownloadTask[];
  steamLogs: UiSteamLogEntry[];
}

function appendPreviewLog(level: string, scope: string, message: string): void {
  previewState.steamLogs.push({
    ts_epoch_ms: Date.now(),
    level,
    scope,
    message,
  });
  if (previewState.steamLogs.length > 200) {
    previewState.steamLogs.splice(0, previewState.steamLogs.length - 200);
  }
}

const previewState: PreviewState = {
  config: clone(MOCK_CONFIG),
  dxvk: clone(MOCK_DXVK_CONF),
  addons: clone(MOCK_ADDONS),
  mountCfg: clone(MOCK_MOUNT_CFG),
  runningGame: {
    running: false,
    pid: null,
    executable: null,
    started_at: null,
    elapsed_seconds: 0,
    command_line: null,
  },
  loggedIn: false,
  steamStatus: {
    auth: { state: "LoggedOut" },
    logged_in: false,
    vac_supported: false,
    vac_reason: "未签名客户端模块（client.dll）无法通过 Valve VAC 安全校验",
    profile_vdf_path: "D:\\srceng\\gmos\\GarrysMod\\garrysmod\\cfg\\hl2sb_steam_profile.vdf",
    profile_vdf_synced: false,
  },
  profile: null,
  ipc: {
    running: false,
    bind_addr: null,
    port: null,
    token_preview: null,
    vac_supported: false,
    logged_in: false,
    endpoints: [
      "GET /v1/health",
      "GET /v1/status",
      "GET /v1/profile",
      "GET /v1/workshop/info/{id}",
      "POST /v1/workshop/download",
      "GET /v1/workshop/tasks",
      "GET /v1/servers",
      "POST /v1/auth/ticket",
    ],
  },
  autostart: {
    supported: true,
    enabled: false,
    registered_command: null,
    current_exe: "D:\\srceng\\opengmod-tools.exe",
    exe_matches: true,
  },
  gameConnection: {
    connected: false,
    last_seen_at: null,
    client_user_agent: null,
    request_count: 0,
    ipc_running: false,
    ipc_url: null,
  },
  downloads: [],
  steamLogs: [
    {
      ts_epoch_ms: Date.now() - 3000,
      level: "info",
      scope: "service",
      message: "预览模式：Steam 登录日志面板已就绪（无真实 CM 网络请求）",
    },
  ],
};

function requirePreviewLogin(): void {
  if (!previewState.loggedIn) {
    throw new Error("LoginRequired: 请先登录 Steam 账号后再使用在线功能");
  }
}

function parseWorkshopIdsLocal(input: string): string[] {
  const seen = new Set<string>();
  const matches = input.match(/\b\d{6,12}\b/g) ?? [];
  const result: string[] = [];
  for (const id of matches) {
    if (!seen.has(id)) {
      seen.add(id);
      result.push(id);
    }
  }
  return result;
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (isTauri()) {
    return invoke<T>(cmd, args);
  }
  return previewDispatch(cmd, args) as Promise<T>;
}

async function previewDispatch(cmd: string, args?: Record<string, unknown>): Promise<unknown> {
  await delay(90);
  switch (cmd) {
    case "get_app_state": {
      const enabledCount = previewState.addons.filter((a) => a.enabled).length;
      const wsCount = previewState.addons.filter((a) => a.workshop_id !== null).length;
      const summary: AppStateSummary = {
        version: "0.1.0-preview",
        config: clone(previewState.config),
        layout: clone(MOCK_LAYOUT),
        running_game: clone(previewState.runningGame),
        steam_status: clone(previewState.steamStatus),
        ipc_status: clone({ ...previewState.ipc, logged_in: previewState.loggedIn }),
        addon_count: previewState.addons.length,
        enabled_addon_count: enabledCount,
        workshop_count: wsCount,
        lua_error_count: MOCK_LUA_ERRORS.reduce((acc, g) => acc + g.count, 0),
        crash_dump_count: MOCK_CRASH_DUMPS.length,
        platform: "preview-browser",
      };
      return summary;
    }
    case "get_config":
      return clone(previewState.config);
    case "save_config": {
      const next = args?.config as AppConfig | undefined;
      if (next) previewState.config = clone(next);
      return clone(previewState.config);
    }
    case "detect_game_layout": {
      const rootPath = (args?.rootPath as string | undefined) ?? (args?.root_path as string | undefined);
      const layout: GameLayout = clone(MOCK_LAYOUT);
      if (rootPath) layout.root_path = rootPath;
      return layout;
    }
    case "launch_game": {
      const profile = (args?.profile as LaunchProfile | undefined) ?? previewState.config.profiles[0];
      const exe = previewState.config.instances[0]?.executable ?? "hl2_launcher.exe";
      previewState.runningGame = {
        running: true,
        pid: 18432,
        executable: exe,
        started_at: new Date().toISOString(),
        elapsed_seconds: 0,
        command_line: buildFullCommandLine(exe, profile),
      };
      return clone(previewState.runningGame);
    }
    case "stop_game": {
      previewState.runningGame = {
        running: false,
        pid: null,
        executable: null,
        started_at: null,
        elapsed_seconds: 0,
        command_line: null,
      };
      return true;
    }
    case "get_running_game": {
      if (previewState.runningGame.running && previewState.runningGame.started_at) {
        const elapsed = Math.floor(
          (Date.now() - new Date(previewState.runningGame.started_at).getTime()) / 1000
        );
        previewState.runningGame.elapsed_seconds = Math.max(0, elapsed);
      }
      return clone(previewState.runningGame);
    }
    case "get_dxvk_conf":
      return clone(previewState.dxvk);
    case "save_dxvk_conf": {
      const raw = (args?.rawContent as string | undefined) ?? (args?.raw_content as string | undefined) ?? "";
      const match = raw.match(/^\s*dxvk\.hud\s*=\s*(.+)$/m);
      previewState.dxvk = {
        ...previewState.dxvk,
        raw_content: raw,
        hud: match ? match[1].trim() : null,
        hud_fps_enabled: Boolean(match && match[1].toLowerCase().includes("fps")),
      };
      return clone(previewState.dxvk);
    }
    case "open_path":
      return true;
    case "scan_addons":
      return clone(previewState.addons);
    case "set_addon_enabled": {
      const id = String(args?.id ?? "");
      const enabled = Boolean(args?.enabled);
      const item = previewState.addons.find((a) => a.id === id);
      if (!item) throw new Error(`未找到插件: ${id}`);
      item.enabled = enabled;
      const updated_file =
        item.source === "LocalFolder" || item.source === "LocalGma"
          ? "garrysmod/addons_disabled.txt"
          : "garrysmod/cfg/addonnomount.txt";
      const result: SetAddonEnabledResult = { id, enabled, updated_file };
      return result;
    }
    case "detect_addon_conflicts": {
      const report: ConflictReport = clone(MOCK_CONFLICTS);
      report.broken_links = clone(previewState.addons.filter((a) => a.broken_link));
      return report;
    }
    case "get_gma_info":
      return MOCK_GMA_INFO(String(args?.path ?? ""));
    case "get_mount_cfg":
      return clone(previewState.mountCfg);
    case "save_mount_cfg": {
      const entries = (args?.entries as MountCfgEntry[] | undefined) ?? [];
      const lines = [
        "//",
        "// mount.cfg - 外部 Source 游戏资源挂载",
        "//",
        '"mountcfg"',
        "{",
        ...entries.map((e) => `\t"${e.key}" "${e.path}"`),
        "}",
      ];
      previewState.mountCfg = {
        ...previewState.mountCfg,
        entries: clone(entries),
        raw_content: lines.join("\n") + "\n",
      };
      return clone(previewState.mountCfg);
    }
    case "create_workshop_junction": {
      const workshopId = String(args?.workshopId ?? args?.workshop_id ?? "");
      const sourcePath = String(args?.sourcePath ?? args?.source_path ?? "");
      if (!/^\d+$/.test(workshopId)) {
        throw new Error("无效的创意工坊 ID，必须为纯数字");
      }
      const targetPath = `D:\\srceng\\gmos\\GarrysMod\\content\\workshop\\garrysmod\\${workshopId}`;
      const existing = previewState.addons.find((a) => a.id === `workshop:${workshopId}`);
      if (!existing) {
        previewState.addons.push({
          id: `workshop:${workshopId}`,
          name: `${workshopId} (Junction 预览)`,
          source: "ContentWorkshop",
          path: targetPath,
          workshop_id: workshopId,
          enabled: true,
          is_link: true,
          link_target: sourcePath,
          broken_link: false,
          size_bytes: 0,
          gma_path: null,
          is_legacy_bin: false,
          file_count: null,
          author: null,
          description: "预览模式下创建的 NTFS Junction 记录",
        });
      }
      const res: JunctionResult = {
        workshop_id: workshopId,
        source_path: sourcePath,
        target_path: targetPath,
        created: true,
        message: "预览模式已模拟创建 NTFS Junction（实际环境需在桌面端执行）",
      };
      return res;
    }
    case "list_log_files":
      return clone(MOCK_LOG_FILES);
    case "read_log_tail": {
      const path = String(args?.path ?? "");
      const entry = MOCK_LOG_FILES.find((f) => f.path === path);
      const content = entry ? (MOCK_LOG_CONTENTS[entry.id] ?? "") : "";
      const chunk: LogChunk = {
        path,
        content,
        next_offset: content.length,
        total_bytes: content.length,
        truncated: false,
      };
      return chunk;
    }
    case "get_lua_errors":
      return clone(MOCK_LUA_ERRORS);
    case "get_dxvk_summary":
      return clone(MOCK_DXVK_SUMMARY);
    case "scan_crash_dumps":
      return clone(MOCK_CRASH_DUMPS);
    case "analyze_crash_dump": {
      const dumpPath = String(args?.path ?? args?.dumpPath ?? "");
      const analysis: CrashDumpAnalysis = {
        dump_path: dumpPath,
        ok: true,
        summary: "预览模式：内置 Minidump 解析器报告示例",
        output: [
          `Dump: ${dumpPath}`,
          "Arch: ARM64 | Streams: 12 | Modules: 3",
          "Exception: 0xC0000005 (EXCEPTION_ACCESS_VIOLATION) @ 0x7FF912345678",
          "Fault Module: client.dll + 0x45678",
        ].join("\n"),
        report: {
          path: dumpPath,
          size_bytes: 14_280_992,
          arch: "ARM64",
          timestamp_epoch: 1766326449,
          stream_count: 12,
          os_version: "Windows 11 (10.0.26100)",
          exception: {
            thread_id: 14208,
            code: 0xc0000005,
            code_name: "EXCEPTION_ACCESS_VIOLATION",
            address: 0x7ff912345678,
            fault_module: "client.dll",
            fault_offset: 0x45678,
          },
          module_count: 3,
          modules: [
            { name: "hl2_launcher.exe", base_addr: 0x7ff700000000, size: 1_245_184 },
            { name: "client.dll", base_addr: 0x7ff912300000, size: 18_874_368 },
            { name: "engine.dll", base_addr: 0x7ff910000000, size: 12_582_912 },
          ],
        },
      };
      return analysis;
    }
    case "steam_get_status":
      return clone(previewState.steamStatus);
    case "steam_login_password": {
      const account = String(args?.account ?? "").trim();
      if (!account) throw new Error("请输入 Steam 账号名");
      previewState.steamStatus = {
        ...previewState.steamStatus,
        auth: {
          state: "AwaitingSteamGuard",
          kind: "Totp",
          hint: "预览模式：输入任意 5 位验证码即可演示登录态",
        },
        logged_in: false,
      };
      return clone(previewState.steamStatus);
    }
    case "steam_start_qr_login": {
      previewState.steamStatus = {
        ...previewState.steamStatus,
        auth: {
          state: "AwaitingQr",
          challenge_url: "https://s.team/q/1/preview-demo-token",
          challenge_id: "preview-qr-1",
        },
        logged_in: false,
      };
      appendPreviewLog("info", "qr", "已创建预览 QR 登录会话（preview-qr-1）");
      return clone(previewState.steamStatus);
    }
    case "steam_poll_qr_login": {
      appendPreviewLog("info", "qr", "轮询预览 QR 会话：等待用户确认");
      return clone(previewState.steamStatus);
    }
    case "steam_get_logs":
      return clone(previewState.steamLogs);
    case "steam_submit_guard": {
      const code = String(args?.code ?? "").trim();
      if (code.length < 4) throw new Error("请输入有效的 Steam Guard 验证码");
      previewState.loggedIn = true;
      previewState.ipc.logged_in = true;
      previewState.profile = {
        steamid64: "76561198012345678",
        personaname: "OpenGMod 预览用户",
        avatar_file: "hl2sb_steam_avatar_76561198012345678.jpg",
        avatar_url: null,
        avatar_data_url: null,
        owns_gmod: true,
        synced_at: null,
      };
      previewState.steamStatus = {
        ...previewState.steamStatus,
        auth: {
          state: "LoggedIn",
          session: {
            steamid64: "76561198012345678",
            account_name: "preview_user",
            personaname: "OpenGMod 预览用户",
            avatar_url: null,
            owns_gmod: true,
            vac_supported: false,
          },
        },
        logged_in: true,
      };
      return clone(previewState.steamStatus);
    }
    case "steam_logout": {
      previewState.loggedIn = false;
      previewState.ipc.logged_in = false;
      previewState.profile = null;
      previewState.steamStatus = {
        ...previewState.steamStatus,
        auth: { state: "LoggedOut" },
        logged_in: false,
        profile_vdf_synced: false,
      };
      return clone(previewState.steamStatus);
    }
    case "steam_get_profile": {
      requirePreviewLogin();
      return clone(previewState.profile);
    }
    case "steam_sync_profile_vdf": {
      requirePreviewLogin();
      if (previewState.profile) {
        previewState.profile.synced_at = new Date().toISOString();
      }
      previewState.steamStatus.profile_vdf_synced = true;
      return {
        path: previewState.steamStatus.profile_vdf_path,
        synced: true,
      };
    }
    case "steam_parse_workshop_input":
      return parseWorkshopIdsLocal(String(args?.input ?? ""));
    case "steam_browse_workshop": {
      const query = (args?.query as WorkshopBrowseQuery | undefined) ?? {
        search_text: null,
        sort: "trend",
        tag: null,
        page: 1,
        days: 7,
      };
      const search = (query.search_text ?? "").trim().toLowerCase();
      const filtered = MOCK_WORKSHOP_BROWSE_ITEMS.filter((item) => {
        if (!search) return true;
        return `${item.title} ${item.author} ${item.id}`.toLowerCase().includes(search);
      });
      const res: WorkshopBrowseResult = {
        page: Math.max(1, query.page || 1),
        total_pages: 1,
        total_items: filtered.length,
        items: clone(filtered),
        source_url: "https://steamcommunity.com/workshop/browse/?appid=4000",
      };
      return res;
    }
    case "steam_get_workshop_info": {
      const id = String(args?.publishedFileId ?? args?.published_file_id ?? args?.id ?? "");
      const known = MOCK_WORKSHOP_ITEMS[id];
      if (known) return clone(known);
      const fallback: WorkshopItem = {
        published_file_id: id,
        title: `工坊项目 #${id}（预览占位）`,
        author: "未知作者（预览）",
        author_steamid: null,
        description: "当前处于浏览器预览模式，实际环境通过 ISteamRemoteStorage 查询真实元数据。",
        file_size: 4_194_304,
        tags: ["Addon"],
        required_ids: [],
        preview_url: null,
        time_updated: Math.floor(Date.now() / 1000),
        subscriptions: 1200,
        already_mounted: previewState.addons.some((a) => a.workshop_id === id),
      };
      return fallback;
    }
    case "steam_get_collection_info": {
      const id = String(args?.collectionId ?? args?.collection_id ?? args?.id ?? "");
      const col: WorkshopCollection = clone(MOCK_COLLECTION);
      col.collection_id = id || col.collection_id;
      return col;
    }
    case "steam_enqueue_download": {
      requirePreviewLogin();
      const ids = (args?.ids as string[] | undefined) ?? [];
      const created: DownloadTask[] = ids.map((id, idx) => {
        const meta = MOCK_WORKSHOP_ITEMS[id];
        return {
          id: `task-${Date.now()}-${idx}`,
          published_file_id: id,
          title: meta?.title ?? `工坊项目 #${id}`,
          status: "Queued",
          progress: idx === 0 ? 32 : 0,
          downloaded_bytes: idx === 0 ? Math.floor((meta?.file_size ?? 4_194_304) * 0.32) : 0,
          total_bytes: meta?.file_size ?? 4_194_304,
          target_path: `D:\\srceng\\gmos\\GarrysMod\\content\\workshop\\garrysmod\\${id}`,
          error: null,
          created_at: new Date().toISOString(),
        };
      });
      previewState.downloads = [...created, ...previewState.downloads];
      return clone(created);
    }
    case "steam_list_downloads":
      return clone(previewState.downloads);
    case "steam_cancel_download": {
      const taskId = String(args?.taskId ?? args?.task_id ?? args?.id ?? "");
      const target = previewState.downloads.find((d) => d.id === taskId);
      if (target && target.status !== "Completed") {
        target.status = "Cancelled";
      }
      return clone(previewState.downloads);
    }
    case "steam_remove_download": {
      const taskId = String(args?.taskId ?? args?.task_id ?? args?.id ?? "");
      previewState.downloads = previewState.downloads.filter((d) => d.id !== taskId);
      return clone(previewState.downloads);
    }
    case "steam_clear_finished_downloads": {
      previewState.downloads = previewState.downloads.filter(
        (d) =>
          d.status === "Queued" ||
          d.status === "FetchingMetadata" ||
          d.status === "Downloading" ||
          d.status === "Extracting"
      );
      return clone(previewState.downloads);
    }
    case "steam_retry_download": {
      const taskId = String(args?.taskId ?? args?.task_id ?? args?.id ?? "");
      const target = previewState.downloads.find((d) => d.id === taskId);
      if (!target) throw new Error(`未找到下载任务: ${taskId}`);
      if (target.status !== "Failed" && target.status !== "Cancelled") {
        throw new Error("仅失败或已取消的任务支持重试");
      }
      target.status = "Queued";
      target.progress = 0;
      target.downloaded_bytes = 0;
      target.error = null;
      return clone(previewState.downloads);
    }
    case "steam_query_servers": {
      requirePreviewLogin();
      const filter = (args?.filter as ServerQueryFilter | undefined) ?? {};
      return clone(
        MOCK_SERVERS.filter((s) => {
          if (filter.non_vac_only && s.vac_secured) return false;
          if (filter.not_empty && s.players === 0) return false;
          if (filter.map && !s.map.toLowerCase().includes(filter.map.toLowerCase())) return false;
          if (
            filter.search &&
            !`${s.name} ${s.addr} ${s.map} ${s.gamemode}`
              .toLowerCase()
              .includes(filter.search.toLowerCase())
          ) {
            return false;
          }
          return true;
        })
      );
    }
    case "steam_request_auth_ticket": {
      requirePreviewLogin();
      const res: AuthTicketResult = {
        supported: false,
        vac_supported: false,
        owns_gmod: true,
        ticket_hex: null,
        reason: "预览模式不签发真实票据。真实环境仅面向非 VAC 社区服提供诚实票据状态；VAC 保护服不支持。",
      };
      return res;
    }
    case "steam_ipc_status":
      return clone({ ...previewState.ipc, logged_in: previewState.loggedIn });
    case "steam_ipc_toggle": {
      const enable = Boolean(args?.enable);
      previewState.ipc = {
        ...previewState.ipc,
        running: enable,
        bind_addr: enable ? "127.0.0.1:48219" : null,
        port: enable ? 48219 : null,
        token_preview: enable ? "ogm_9f4e...a12c" : null,
        logged_in: previewState.loggedIn,
      };
      return clone(previewState.ipc);
    }
    case "get_autostart_status":
      return clone(previewState.autostart);
    case "set_autostart": {
      const enabled = Boolean(args?.enabled);
      const startMinimized = Boolean(args?.startMinimized ?? args?.start_minimized);
      const exe = previewState.autostart.current_exe ?? "D:\\srceng\\opengmod-tools.exe";
      previewState.autostart = {
        ...previewState.autostart,
        supported: true,
        enabled,
        registered_command: enabled ? `"${exe}"${startMinimized ? " --silent" : ""}` : null,
        exe_matches: true,
      };
      previewState.config = {
        ...previewState.config,
        auto_start_on_boot: enabled,
        start_minimized: startMinimized,
      };
      return clone(previewState.autostart);
    }
    case "get_follow_game_launch_info": {
      const info: FollowGameLaunchInfo = {
        exe_path: "D:\\srceng\\opengmod-tools.exe",
        command_line: '"D:\\srceng\\opengmod-tools.exe" --with-game --silent',
        script:
          "Start-Process -FilePath 'D:\\srceng\\opengmod-tools.exe' -ArgumentList '--with-game','--silent' -WindowStyle Hidden",
        ipc_json_path: "%LOCALAPPDATA%\\org.opengmod.tools\\ipc.json",
        start_minimized: previewState.config.start_minimized,
        follow_game_launch_enabled: previewState.config.follow_game_launch,
      };
      return info;
    }
    case "get_game_connection_status": {
      const status: GameConnectionStatus = {
        connected: previewState.gameConnection.connected,
        last_seen_at: previewState.gameConnection.last_seen_at,
        client_user_agent: previewState.gameConnection.client_user_agent,
        request_count: previewState.gameConnection.request_count,
        ipc_running: previewState.ipc.running,
        ipc_url:
          previewState.ipc.running && previewState.ipc.bind_addr
            ? `http://${previewState.ipc.bind_addr}`
            : null,
      };
      previewState.gameConnection = status;
      return clone(status);
    }
    case "take_pending_navigation":
      return null;
    case "launch_companion_background": {
      previewState.ipc = {
        ...previewState.ipc,
        running: true,
        bind_addr: "127.0.0.1:48219",
        port: 48219,
        token_preview: "ogm_9f4e...a12c",
        logged_in: previewState.loggedIn,
      };
      return true;
    }
    case "get_system_proxy":
      return null;
    case "test_proxy": {
      const mode = previewState.config.proxy_mode ?? "system";
      const effective =
        mode === "custom"
          ? previewState.config.proxy_url || null
          : mode === "system"
            ? null
            : null;
      const result: ProxyTestResult = {
        ok: true,
        status: 200,
        latency_ms: 142,
        effective_proxy: effective,
        error: null,
      };
      return result;
    }
    default:
      throw new Error(`未知命令: ${cmd}`);
  }
}

// ---------------------------------------------------------------------------
// Exported typed API covering all Tauri commands exposed by the desktop shell
// ---------------------------------------------------------------------------

export const api = {
  // App / Config / Game
  getAppState: () => call<AppStateSummary>("get_app_state"),
  getConfig: () => call<AppConfig>("get_config"),
  saveConfig: (config: AppConfig) => call<AppConfig>("save_config", { config }),
  detectGameLayout: (rootPath: string) => call<GameLayout>("detect_game_layout", { rootPath }),
  launchGame: (profile: LaunchProfile) => call<RunningGameInfo>("launch_game", { profile }),
  stopGame: () => call<boolean>("stop_game"),
  getRunningGame: () => call<RunningGameInfo>("get_running_game"),
  getDxvkConf: () => call<DxvkConf>("get_dxvk_conf"),
  saveDxvkConf: (rawContent: string) => call<DxvkConf>("save_dxvk_conf", { rawContent }),
  openPath: (path: string) => call<boolean>("open_path", { path }),

  // Addons / Mounts
  scanAddons: () => call<AddonEntry[]>("scan_addons"),
  setAddonEnabled: (id: string, enabled: boolean) =>
    call<SetAddonEnabledResult>("set_addon_enabled", { id, enabled }),
  detectAddonConflicts: () => call<ConflictReport>("detect_addon_conflicts"),
  getGmaInfo: (path: string) => call<GmaInfo>("get_gma_info", { path }),
  getMountCfg: () => call<MountCfg>("get_mount_cfg"),
  saveMountCfg: (entries: MountCfgEntry[]) => call<MountCfg>("save_mount_cfg", { entries }),
  createWorkshopJunction: (workshopId: string, sourcePath: string) =>
    call<JunctionResult>("create_workshop_junction", { workshopId, sourcePath }),

  // Logs / Crash Dumps
  listLogFiles: () => call<LogFileInfo[]>("list_log_files"),
  readLogTail: (path: string, maxBytes = 65536, offset: number | null = null) =>
    call<LogChunk>("read_log_tail", { path, maxBytes, offset }),
  getLuaErrors: () => call<LuaErrorGroup[]>("get_lua_errors"),
  getDxvkSummary: () => call<DxvkSummary>("get_dxvk_summary"),
  scanCrashDumps: () => call<CrashDumpEntry[]>("scan_crash_dumps"),
  analyzeCrashDump: (path: string) => call<CrashDumpAnalysis>("analyze_crash_dump", { path }),

  // Steam Service (Account-gated!)
  steamGetStatus: () => call<SteamStatusResponse>("steam_get_status"),
  steamLoginPassword: (account: string, password: string, remember: boolean) =>
    call<SteamStatusResponse>("steam_login_password", { account, password, remember }),
  steamStartQrLogin: () => call<SteamStatusResponse>("steam_start_qr_login"),
  steamPollQrLogin: (challengeId?: string | null) =>
    call<SteamStatusResponse>("steam_poll_qr_login", {
      challengeId: challengeId ?? null,
    }),
  steamSubmitGuard: (kind: SteamGuardKind, code: string) =>
    call<SteamStatusResponse>("steam_submit_guard", { kind, code }),
  steamLogout: () => call<SteamStatusResponse>("steam_logout"),
  steamGetProfile: () => call<PlayerProfile>("steam_get_profile"),
  steamSyncProfileVdf: () =>
    call<{ path: string | null; synced: boolean }>("steam_sync_profile_vdf"),
  steamParseWorkshopInput: (input: string) =>
    call<string[]>("steam_parse_workshop_input", { input }),
  steamBrowseWorkshop: (query: WorkshopBrowseQuery) =>
    call<WorkshopBrowseResult>("steam_browse_workshop", { query }),
  steamGetWorkshopInfo: (publishedFileId: string) =>
    call<WorkshopItem>("steam_get_workshop_info", { publishedFileId }),
  steamGetCollectionInfo: (collectionId: string) =>
    call<WorkshopCollection>("steam_get_collection_info", { collectionId }),
  steamEnqueueDownload: (ids: string[]) =>
    call<DownloadTask[]>("steam_enqueue_download", { ids }),
  steamListDownloads: () => call<DownloadTask[]>("steam_list_downloads"),
  steamCancelDownload: (taskId: string) =>
    call<DownloadTask[]>("steam_cancel_download", { taskId }),
  steamRemoveDownload: (taskId: string, deleteFiles = false) =>
    call<DownloadTask[]>("steam_remove_download", { taskId, deleteFiles }),
  steamClearFinishedDownloads: () =>
    call<DownloadTask[]>("steam_clear_finished_downloads"),
  steamRetryDownload: (taskId: string) =>
    call<DownloadTask[]>("steam_retry_download", { taskId }),
  steamQueryServers: (filter: ServerQueryFilter) =>
    call<ServerEntry[]>("steam_query_servers", { filter }),
  steamRequestAuthTicket: (serverAddr?: string) =>
    call<AuthTicketResult>("steam_request_auth_ticket", { serverAddr: serverAddr ?? null }),
  steamIpcStatus: () => call<IpcStatus>("steam_ipc_status"),
  steamIpcToggle: (enable: boolean) => call<IpcStatus>("steam_ipc_toggle", { enable }),
  steamGetLogs: () => call<UiSteamLogEntry[]>("steam_get_logs"),

  // Background / Autostart / Game connection
  getAutostartStatus: () => call<AutostartStatus>("get_autostart_status"),
  setAutostart: (enabled: boolean, startMinimized: boolean) =>
    call<AutostartStatus>("set_autostart", { enabled, startMinimized }),
  getFollowGameLaunchInfo: () =>
    call<FollowGameLaunchInfo>("get_follow_game_launch_info"),
  getGameConnectionStatus: () =>
    call<GameConnectionStatus>("get_game_connection_status"),
  takePendingNavigation: () =>
    call<NavigatePayload | null>("take_pending_navigation"),
  launchCompanionBackground: () => call<boolean>("launch_companion_background"),
  getSystemProxy: () => call<string | null>("get_system_proxy"),
  testProxy: () => call<ProxyTestResult>("test_proxy"),
};
