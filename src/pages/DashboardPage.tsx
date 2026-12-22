import {
  Play,
  Square,
  ShieldAlert,
  ShieldCheck,
  Puzzle,
  Bug,
  FolderOpen,
  Cpu,
  HardDrive,
  ArrowRight,
  RefreshCw,
} from "lucide-react";
import type { AppStateSummary, NavPage } from "../types/models";
import { formatDuration } from "../utils/format";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";

interface DashboardPageProps {
  state: AppStateSummary;
  onRefresh: () => void;
  onNavigate: (page: NavPage) => void;
  onQuickLaunch: () => void;
  onStopGame: () => void;
  onOpenRoot: () => void;
  busy: boolean;
}

export function DashboardPage({
  state,
  onRefresh,
  onNavigate,
  onQuickLaunch,
  onStopGame,
  onOpenRoot,
  busy,
}: DashboardPageProps) {
  const activeInstance =
    state.config.instances.find((i) => i.id === state.config.active_instance_id) ??
    state.config.instances[0];
  const activeProfile =
    state.config.profiles.find((p) => p.id === state.config.active_profile_id) ??
    state.config.profiles[0];
  const loggedIn = state.steam_status.logged_in;
  const session =
    state.steam_status.auth.state === "LoggedIn" ? state.steam_status.auth.session : null;

  return (
    <div className="space-y-5">
      <PageHeader
        title="概览"
        subtitle="OpenGMod 本地环境、Steam 登录门控、插件挂载与诊断状态一览。"
        actions={
          <>
            <button
              type="button"
              onClick={onOpenRoot}
              className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12.5px] font-medium"
            >
              <FolderOpen className="h-3.5 w-3.5" />
              打开游戏目录
            </button>
            <button
              type="button"
              onClick={onRefresh}
              disabled={busy}
              className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12.5px] font-medium"
            >
              <RefreshCw className={`h-3.5 w-3.5 ${busy ? "animate-spin" : ""}`} />
              刷新
            </button>
          </>
        }
      />

      {/* Quick Launch Banner */}
      <section className="surface-card flex flex-wrap items-center justify-between gap-4 rounded-xl p-5">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-[15px] font-semibold">
              {activeInstance?.name ?? "未配置游戏实例"}
            </h2>
            {state.layout && (
              <StatusBadge tone={state.layout.arch === "ARM64" ? "accent" : "neutral"} mono>
                <Cpu className="h-3 w-3" />
                {state.layout.arch}
              </StatusBadge>
            )}
            {state.running_game.running ? (
              <StatusBadge tone="ok" mono>
                运行中 PID {state.running_game.pid} · {formatDuration(state.running_game.elapsed_seconds)}
              </StatusBadge>
            ) : (
              <StatusBadge tone="neutral">未运行</StatusBadge>
            )}
          </div>
          <div
            className="mt-1.5 truncate font-mono text-[12px]"
            style={{ color: "var(--text-secondary)" }}
          >
            {activeInstance?.root_path ?? "请前往设置配置游戏根目录"}
          </div>
          {activeProfile && (
            <div className="mt-2 flex flex-wrap items-center gap-2 text-[12px]" style={{ color: "var(--text-muted)" }}>
              <span>默认配置：{activeProfile.name}</span>
              <span>·</span>
              <span className="font-mono">-branch {activeProfile.branch || "dev"}</span>
              <span>·</span>
              <span className="font-mono">
                {activeProfile.width}x{activeProfile.height}
              </span>
              {activeProfile.map && (
                <>
                  <span>·</span>
                  <span className="font-mono">+map {activeProfile.map}</span>
                </>
              )}
            </div>
          )}
        </div>

        <div className="flex items-center gap-2.5">
          {state.running_game.running ? (
            <button
              type="button"
              onClick={onStopGame}
              disabled={busy}
              className="btn-danger inline-flex items-center gap-2 rounded-lg px-4 py-2 text-[13px] font-semibold"
            >
              <Square className="h-3.5 w-3.5 fill-current" />
              停止游戏
            </button>
          ) : (
            <button
              type="button"
              onClick={onQuickLaunch}
              disabled={busy || !activeProfile}
              className="btn-primary inline-flex items-center gap-2 rounded-lg px-5 py-2 text-[13px] font-semibold"
            >
              <Play className="h-3.5 w-3.5 fill-current" />
              快速启动
            </button>
          )}
          <button
            type="button"
            onClick={() => onNavigate("launch")}
            className="btn-ghost inline-flex items-center gap-1 rounded-lg px-3 py-2 text-[12.5px] font-medium"
          >
            参数
            <ArrowRight className="h-3.5 w-3.5" />
          </button>
        </div>
      </section>

      {/* Steam Status Card (explicit honest login gate) */}
      <section
        className="surface-card flex flex-wrap items-center justify-between gap-4 rounded-xl p-4"
        style={{
          borderColor: loggedIn ? "var(--border-subtle)" : "rgba(240, 151, 59, 0.35)",
        }}
      >
        <div className="flex items-start gap-3">
          <div
            className="mt-0.5 flex h-9 w-9 shrink-0 items-center justify-center rounded-lg"
            style={{
              backgroundColor: loggedIn ? "var(--status-ok-soft)" : "var(--status-warn-soft)",
              color: loggedIn ? "var(--status-ok)" : "var(--status-warn)",
            }}
          >
            {loggedIn ? (
              <ShieldCheck className="h-4.5 w-4.5" />
            ) : (
              <ShieldAlert className="h-4.5 w-4.5" />
            )}
          </div>
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-[13.5px] font-semibold">
                {loggedIn
                  ? `Steam 已登录：${session?.personaname ?? "账号已连接"}`
                  : "未登录：在线功能已锁定"}
              </span>
              <StatusBadge tone="amber">VAC 保护服: 不支持</StatusBadge>
            </div>
            <p className="mt-0.5 text-[12px]" style={{ color: "var(--text-secondary)" }}>
              {loggedIn
                ? `SteamID64: ${session?.steamid64 ?? "--"} · IPC ${
                    state.ipc_status.running
                      ? `运行中 (${state.ipc_status.bind_addr})`
                      : "未启动"
                  }`
                : "工坊下载、个人资料同步、服务器列表查询与非 VAC 票据接口均需先登录 Steam 账号。"}
            </p>
          </div>
        </div>
        <button
          type="button"
          onClick={() => onNavigate("steam")}
          className={loggedIn ? "btn-ghost rounded-lg px-3 py-1.5 text-[12.5px] font-medium" : "btn-amber rounded-lg px-3.5 py-1.5 text-[12.5px] font-semibold"}
        >
          {loggedIn ? "管理 Steam 服务" : "前往登录"}
        </button>
      </section>

      {/* Metrics Grid */}
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-4">
        <button
          type="button"
          onClick={() => onNavigate("addons")}
          className="surface-card rounded-xl p-4 text-left transition-colors hover:border-[var(--border-strong)]"
        >
          <div className="flex items-center justify-between">
            <span className="text-[12px]" style={{ color: "var(--text-muted)" }}>
              已挂载插件
            </span>
            <Puzzle className="h-4 w-4" style={{ color: "var(--accent-primary)" }} />
          </div>
          <div className="mt-2 flex items-baseline gap-2">
            <span className="text-2xl font-semibold tabular-nums">
              {state.enabled_addon_count}
            </span>
            <span className="text-[12px] tabular-nums" style={{ color: "var(--text-muted)" }}>
              / {state.addon_count} 总计
            </span>
          </div>
          <div className="mt-2 text-[11.5px]" style={{ color: "var(--text-secondary)" }}>
            含工坊项 {state.workshop_count} 个
          </div>
        </button>

        <button
          type="button"
          onClick={() => onNavigate("logs")}
          className="surface-card rounded-xl p-4 text-left transition-colors hover:border-[var(--border-strong)]"
        >
          <div className="flex items-center justify-between">
            <span className="text-[12px]" style={{ color: "var(--text-muted)" }}>
              最近 Lua 错误
            </span>
            <Bug
              className="h-4 w-4"
              style={{
                color: state.lua_error_count > 0 ? "var(--status-warn)" : "var(--status-ok)",
              }}
            />
          </div>
          <div className="mt-2 flex items-baseline gap-2">
            <span className="text-2xl font-semibold tabular-nums">
              {state.lua_error_count}
            </span>
            <span className="text-[12px]" style={{ color: "var(--text-muted)" }}>
              次累计
            </span>
          </div>
          <div className="mt-2 text-[11.5px]" style={{ color: "var(--text-secondary)" }}>
            来源 lua_errors_server.txt
          </div>
        </button>

        <button
          type="button"
          onClick={() => onNavigate("logs")}
          className="surface-card rounded-xl p-4 text-left transition-colors hover:border-[var(--border-strong)]"
        >
          <div className="flex items-center justify-between">
            <span className="text-[12px]" style={{ color: "var(--text-muted)" }}>
              崩溃转储 (.mdmp)
            </span>
            <HardDrive
              className="h-4 w-4"
              style={{
                color: state.crash_dump_count > 0 ? "var(--status-err)" : "var(--status-ok)",
              }}
            />
          </div>
          <div className="mt-2 flex items-baseline gap-2">
            <span className="text-2xl font-semibold tabular-nums">
              {state.crash_dump_count}
            </span>
            <span className="text-[12px]" style={{ color: "var(--text-muted)" }}>
              个文件
            </span>
          </div>
          <div className="mt-2 text-[11.5px]" style={{ color: "var(--text-secondary)" }}>
            点击前往诊断与分析
          </div>
        </button>

        <button
          type="button"
          onClick={() => onNavigate("launch")}
          className="surface-card rounded-xl p-4 text-left transition-colors hover:border-[var(--border-strong)]"
        >
          <div className="flex items-center justify-between">
            <span className="text-[12px]" style={{ color: "var(--text-muted)" }}>
              已检测地图 / 执行文件
            </span>
            <Cpu className="h-4 w-4" style={{ color: "var(--accent-amber)" }} />
          </div>
          <div className="mt-2 flex items-baseline gap-2">
            <span className="text-2xl font-semibold tabular-nums">
              {state.layout?.maps.length ?? 0}
            </span>
            <span className="text-[12px]" style={{ color: "var(--text-muted)" }}>
              张 BSP 地图
            </span>
          </div>
          <div className="mt-2 truncate font-mono text-[11.5px]" style={{ color: "var(--text-secondary)" }}>
            {state.layout?.executable ?? "未检测到启动器"}
          </div>
        </button>
      </div>

      {/* Environment Summary */}
      <section className="surface-card rounded-xl p-5">
        <div className="mb-3 flex items-center justify-between">
          <h3 className="text-[13.5px] font-semibold">安装布局检查</h3>
          <StatusBadge tone={state.layout?.has_gameinfo ? "ok" : "warn"}>
            {state.layout?.has_gameinfo ? "gameinfo.txt 就绪" : "未找到 gameinfo.txt"}
          </StatusBadge>
        </div>
        <div className="grid grid-cols-1 gap-3 text-[12.5px] md:grid-cols-3">
          <div className="surface-inset rounded-lg p-3">
            <div style={{ color: "var(--text-muted)" }}>启动可执行文件</div>
            <div className="mt-1 font-mono font-medium">
              {state.layout?.executable ?? "--"}
            </div>
          </div>
          <div className="surface-inset rounded-lg p-3">
            <div style={{ color: "var(--text-muted)" }}>DXVK 配置</div>
            <div className="mt-1 font-medium">
              {state.layout?.has_dxvk_conf ? "已检测到 dxvk.conf" : "未创建"}
            </div>
          </div>
          <div className="surface-inset rounded-lg p-3">
            <div style={{ color: "var(--text-muted)" }}>运行环境平台</div>
            <div className="mt-1 font-mono font-medium">{state.platform}</div>
          </div>
        </div>
      </section>
    </div>
  );
}
