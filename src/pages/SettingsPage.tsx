import { useCallback, useEffect, useState } from "react";
import {
  Save,
  FolderSearch,
  Sun,
  Moon,
  Monitor,
  Smartphone,
  Radio,
  Power,
  Copy,
  Play,
  Terminal,
  RotateCw,
  Globe,
  Activity,
} from "lucide-react";
import { api } from "../api/client";
import type {
  AppConfig,
  AutostartStatus,
  FollowGameLaunchInfo,
  GameConnectionStatus,
  IpcStatus,
  ProxyMode,
  ProxyTestResult,
  ThemeMode,
} from "../types/models";
import { formatTimestamp } from "../utils/format";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";

interface SettingsPageProps {
  config: AppConfig;
  ipcStatus: IpcStatus;
  gameConnection?: GameConnectionStatus | null;
  theme: ThemeMode;
  resolvedTheme: "dark" | "light";
  onSetTheme: (next: ThemeMode) => void;
  onSaveConfig: (next: AppConfig) => Promise<void>;
  onNotify: (tone: "ok" | "err" | "info", message: string) => void;
}

interface ToggleRowProps {
  title: string;
  description: string;
  checked: boolean;
  onChange: (next: boolean) => void;
}

function ToggleRow({ title, description, checked, onChange }: ToggleRowProps) {
  return (
    <label className="surface-inset flex cursor-pointer items-center justify-between rounded-lg p-3.5">
      <div>
        <div className="text-[13px] font-medium">{title}</div>
        <div className="text-[11.5px]" style={{ color: "var(--text-muted)" }}>
          {description}
        </div>
      </div>
      <input
        type="checkbox"
        checked={checked}
        onChange={(e) => onChange(e.target.checked)}
        className="h-4 w-4 accent-[var(--accent-primary)]"
      />
    </label>
  );
}

async function copyTextToClipboard(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall back to the legacy textarea copy path below
  }
  try {
    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.top = "-1000px";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(textarea);
    return ok;
  } catch {
    return false;
  }
}

export function SettingsPage({
  config,
  ipcStatus,
  gameConnection = null,
  theme,
  resolvedTheme,
  onSetTheme,
  onSaveConfig,
  onNotify,
}: SettingsPageProps) {
  const activeInstance =
    config.instances.find((i) => i.id === config.active_instance_id) ?? config.instances[0];
  const [rootPath, setRootPath] = useState(activeInstance?.root_path ?? "");
  const [executable, setExecutable] = useState(activeInstance?.executable ?? "hl2_launcher.exe");
  const [steamPath, setSteamPath] = useState(config.steam_install_path ?? "");
  const [devMode, setDevMode] = useState(config.developer_mode);
  const [autoIpc, setAutoIpc] = useState(config.ipc_auto_start);
  const [closeToTray, setCloseToTray] = useState(config.close_to_tray);
  const [startMinimized, setStartMinimized] = useState(config.start_minimized);
  const [autoStartOnBoot, setAutoStartOnBoot] = useState(config.auto_start_on_boot);
  const [autoFocusOnRequest, setAutoFocusOnRequest] = useState(config.auto_focus_on_request);
  const [followGameLaunch, setFollowGameLaunch] = useState(config.follow_game_launch);
  const [proxyMode, setProxyMode] = useState<ProxyMode>(config.proxy_mode ?? "system");
  const [proxyUrl, setProxyUrl] = useState(config.proxy_url ?? "");
  const [systemProxy, setSystemProxy] = useState<string | null>(null);
  const [testingProxy, setTestingProxy] = useState(false);
  const [proxyTestResult, setProxyTestResult] = useState<ProxyTestResult | null>(null);
  const [autostartStatus, setAutostartStatus] = useState<AutostartStatus | null>(null);
  const [followInfo, setFollowInfo] = useState<FollowGameLaunchInfo | null>(null);
  const [syncingAutostart, setSyncingAutostart] = useState(false);
  const [launchingCompanion, setLaunchingCompanion] = useState(false);
  const [saving, setSaving] = useState(false);

  const refreshAutostart = useCallback(async () => {
    try {
      setAutostartStatus(await api.getAutostartStatus());
    } catch {
      // Status probing failures are non-fatal on the settings page
    }
  }, []);

  const refreshFollowInfo = useCallback(async () => {
    try {
      setFollowInfo(await api.getFollowGameLaunchInfo());
    } catch {
      // Launch helper info is optional when the backend does not expose it
    }
  }, []);

  const refreshSystemProxy = useCallback(async () => {
    try {
      setSystemProxy(await api.getSystemProxy());
    } catch {
      setSystemProxy(null);
    }
  }, []);

  useEffect(() => {
    void refreshAutostart();
    void refreshFollowInfo();
    void refreshSystemProxy();
  }, [refreshAutostart, refreshFollowInfo, refreshSystemProxy]);

  const handleDetect = async () => {
    try {
      const layout = await api.detectGameLayout(rootPath.trim());
      if (layout.executable) setExecutable(layout.executable);
      onNotify(
        "ok",
        `已识别游戏布局：架构 ${layout.arch}，地图 ${layout.maps.length} 张`
      );
    } catch (err) {
      onNotify("err", String(err));
    }
  };

  const handleSyncAutostart = async () => {
    setSyncingAutostart(true);
    try {
      const status = await api.setAutostart(true, startMinimized);
      setAutostartStatus(status);
      setAutoStartOnBoot(true);
      onNotify("ok", "已同步开机自启动路径");
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setSyncingAutostart(false);
    }
  };

  const handleCopyCommand = async () => {
    if (!followInfo?.command_line) return;
    const ok = await copyTextToClipboard(followInfo.command_line);
    if (ok) onNotify("ok", "已复制跟随游戏启动命令");
    else onNotify("err", "复制失败，请手动选中复制");
  };

  const handleCopyScript = async () => {
    if (!followInfo?.script) return;
    const ok = await copyTextToClipboard(followInfo.script);
    if (ok) onNotify("ok", "已复制跟随游戏启动脚本");
    else onNotify("err", "复制失败，请手动选中复制");
  };

  const handleLaunchCompanion = async () => {
    setLaunchingCompanion(true);
    try {
      await api.launchCompanionBackground();
      onNotify("ok", "已切换到后台驻留并保持 IPC 服务");
      void refreshFollowInfo();
      void refreshAutostart();
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setLaunchingCompanion(false);
    }
  };

  const handleSave = async () => {
    setSaving(true);
    try {
      const instances = config.instances.map((inst) =>
        inst.id === activeInstance?.id
          ? { ...inst, root_path: rootPath.trim(), executable: executable.trim() }
          : inst
      );
      await onSaveConfig({
        ...config,
        instances,
        steam_install_path: steamPath.trim() || null,
        developer_mode: devMode,
        ipc_auto_start: autoIpc,
        close_to_tray: closeToTray,
        start_minimized: startMinimized,
        auto_start_on_boot: autoStartOnBoot,
        auto_focus_on_request: autoFocusOnRequest,
        follow_game_launch: followGameLaunch,
        proxy_mode: proxyMode,
        proxy_url: proxyUrl.trim() || null,
        theme,
      });
      onNotify("ok", "设置已保存");
      try {
        const status = await api.setAutostart(autoStartOnBoot, startMinimized);
        setAutostartStatus(status);
      } catch (err) {
        onNotify("err", `配置已保存，但同步开机自启动设置失败：${String(err)}`);
      }
      void refreshFollowInfo();
      void refreshAutostart();
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleTestProxy = async () => {
    setTestingProxy(true);
    setProxyTestResult(null);
    try {
      await onSaveConfig({
        ...config,
        proxy_mode: proxyMode,
        proxy_url: proxyUrl.trim() || null,
        theme,
      });
      const result = await api.testProxy();
      setProxyTestResult(result);
      if (result.ok) {
        onNotify("ok", `工坊连通性测试成功（HTTP ${result.status ?? 200}，${result.latency_ms} ms）`);
      } else {
        onNotify("err", result.error ?? "工坊连通性测试失败");
      }
    } catch (err) {
      const msg = String(err);
      setProxyTestResult({
        ok: false,
        status: null,
        latency_ms: 0,
        effective_proxy: null,
        error: msg,
      });
      onNotify("err", msg);
    } finally {
      setTestingProxy(false);
    }
  };

  const autostartTone: "neutral" | "warn" | "ok" = !autostartStatus
    ? "neutral"
    : !autostartStatus.supported
      ? "warn"
      : autostartStatus.enabled
        ? autostartStatus.exe_matches
          ? "ok"
          : "warn"
        : "neutral";
  const gameConnected = Boolean(gameConnection?.connected);
  const ipcRunning = gameConnection?.ipc_running ?? ipcStatus.running;
  const ipcAddress = gameConnection?.ipc_url ?? (ipcStatus.running ? ipcStatus.bind_addr : null);
  const showSyncHint =
    autoStartOnBoot || Boolean(autostartStatus?.enabled && !autostartStatus.exe_matches);

  return (
    <div className="space-y-5">
      <PageHeader
        title="设置"
        subtitle="配置游戏安装目录、可选本机 Steam 复用路径、外观主题、后台与启动行为以及开发者 / Android 集成选项。"
        actions={
          <button
            type="button"
            onClick={() => void handleSave()}
            disabled={saving}
            className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
          >
            <Save className="h-3.5 w-3.5" />
            {saving ? "保存中..." : "保存设置"}
          </button>
        }
      />

      {/* Paths */}
      <section className="surface-card space-y-4 rounded-xl p-5">
        <h2 className="text-[14px] font-semibold">路径配置</h2>
        <div className="space-y-3">
          <div>
            <label className="mb-1 block text-[12px]" style={{ color: "var(--text-secondary)" }}>
              OpenGMod 游戏根目录
            </label>
            <div className="flex gap-2">
              <input
                type="text"
                value={rootPath}
                onChange={(e) => setRootPath(e.target.value)}
                className="ui-input flex-1 px-3 py-1.5 font-mono text-[12.5px]"
              />
              <button
                type="button"
                onClick={() => void handleDetect()}
                className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12px] font-medium"
              >
                <FolderSearch className="h-3.5 w-3.5" />
                检测布局
              </button>
            </div>
          </div>

          <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
            <div>
              <label className="mb-1 block text-[12px]" style={{ color: "var(--text-secondary)" }}>
                启动可执行文件
              </label>
              <input
                type="text"
                value={executable}
                onChange={(e) => setExecutable(e.target.value)}
                className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
              />
            </div>
            <div>
              <label className="mb-1 block text-[12px]" style={{ color: "var(--text-secondary)" }}>
                本机 Steam 安装路径（可选，仅用于工坊 Junction 复用）
              </label>
              <input
                type="text"
                value={steamPath}
                onChange={(e) => setSteamPath(e.target.value)}
                placeholder="C:\Program Files (x86)\Steam"
                className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
              />
            </div>
          </div>
        </div>
      </section>

      {/* Network & Proxy */}
      <section className="surface-card space-y-4 rounded-xl p-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Globe className="h-4.5 w-4.5" style={{ color: "var(--accent-primary)" }} />
            <h2 className="text-[14px] font-semibold">网络与代理</h2>
          </div>
          <button
            type="button"
            onClick={() => void handleTestProxy()}
            disabled={testingProxy || (proxyMode === "custom" && !proxyUrl.trim())}
            className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12px] font-medium"
          >
            <Activity className={`h-3.5 w-3.5 ${testingProxy ? "animate-pulse" : ""}`} />
            {testingProxy ? "测试中..." : "测试连通性"}
          </button>
        </div>

        <div
          className="inline-flex flex-wrap rounded-lg border p-0.5"
          style={{
            backgroundColor: "var(--bg-surface-2)",
            borderColor: "var(--border-subtle)",
          }}
        >
          {(
            [
              { id: "system", label: "跟随系统代理" },
              { id: "custom", label: "手动代理" },
              { id: "direct", label: "直连" },
            ] as const
          ).map((opt) => {
            const active = proxyMode === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => {
                  setProxyMode(opt.id);
                  setProxyTestResult(null);
                }}
                className="rounded-md px-3 py-1.5 text-[12.5px] font-medium transition-colors"
                style={{
                  backgroundColor: active ? "var(--bg-surface)" : "transparent",
                  color: active ? "var(--text-primary)" : "var(--text-muted)",
                }}
              >
                {opt.label}
              </button>
            );
          })}
        </div>

        {proxyMode === "system" && (
          <div className="surface-inset flex flex-wrap items-center justify-between gap-2 rounded-lg p-3 text-[12px]">
            <span style={{ color: "var(--text-secondary)" }}>当前检测到的系统代理</span>
            <div className="flex items-center gap-2">
              <span className="font-mono font-medium">
                {systemProxy || "未检测到"}
              </span>
              <button
                type="button"
                onClick={() => void refreshSystemProxy()}
                className="btn-ghost rounded-md p-1"
                title="重新检测系统代理"
              >
                <RotateCw className="h-3 w-3" />
              </button>
            </div>
          </div>
        )}

        {proxyMode === "custom" && (
          <div className="space-y-1.5">
            <label className="block text-[12px]" style={{ color: "var(--text-secondary)" }}>
              代理服务器地址
            </label>
            <input
              type="text"
              value={proxyUrl}
              onChange={(e) => setProxyUrl(e.target.value)}
              placeholder="http://127.0.0.1:7897"
              className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
            />
            <p className="text-[11.5px]" style={{ color: "var(--text-muted)" }}>
              支持 HTTP / HTTPS 代理（如 <code className="font-mono">http://127.0.0.1:7897</code>）；可直接填写{" "}
              <code className="font-mono">host:port</code>。暂不支持 SOCKS5。
            </p>
          </div>
        )}

        {proxyMode === "direct" && (
          <p className="text-[12px]" style={{ color: "var(--text-secondary)" }}>
            绕过系统与环境变量代理，直接连接 Steam 服务器。
          </p>
        )}

        {proxyTestResult && (
          <div
            className="rounded-lg border p-3 text-[12px]"
            style={{
              backgroundColor: proxyTestResult.ok
                ? "var(--status-ok-soft)"
                : "var(--status-err-soft)",
              borderColor: proxyTestResult.ok
                ? "rgba(52, 211, 153, 0.35)"
                : "rgba(251, 113, 133, 0.35)",
            }}
          >
            <div className="flex flex-wrap items-center gap-2">
              <StatusBadge tone={proxyTestResult.ok ? "ok" : "err"}>
                {proxyTestResult.ok ? "连通正常" : "连接失败"}
              </StatusBadge>
              {proxyTestResult.status !== null && (
                <StatusBadge tone="neutral" mono>
                  HTTP {proxyTestResult.status}
                </StatusBadge>
              )}
              <StatusBadge tone="neutral" mono>
                {proxyTestResult.latency_ms} ms
              </StatusBadge>
              <span className="font-mono text-[11.5px]" style={{ color: "var(--text-secondary)" }}>
                生效代理：{proxyTestResult.effective_proxy || "直连"}
              </span>
            </div>
            {proxyTestResult.error && (
              <div className="mt-1.5 break-all" style={{ color: "var(--status-err)" }}>
                {proxyTestResult.error}
              </div>
            )}
          </div>
        )}
      </section>

      {/* Appearance */}
      <section className="surface-card flex flex-wrap items-center justify-between gap-4 rounded-xl p-5">
        <div>
          <h2 className="text-[14px] font-semibold">外观主题</h2>
          <p className="mt-0.5 text-[12px]" style={{ color: "var(--text-secondary)" }}>
            默认跟随系统明暗偏好（当前解析为{resolvedTheme === "dark" ? "深色" : "浅色"}），也可手动锁定深色或浅色。
          </p>
        </div>
        <div
          className="inline-flex rounded-lg border p-0.5"
          style={{
            backgroundColor: "var(--bg-surface-2)",
            borderColor: "var(--border-subtle)",
          }}
        >
          {(
            [
              { id: "system", label: "跟随系统", icon: Monitor },
              { id: "dark", label: "深色", icon: Moon },
              { id: "light", label: "浅色", icon: Sun },
            ] as const
          ).map((opt) => {
            const Icon = opt.icon;
            const active = theme === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => onSetTheme(opt.id)}
                className="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-[12.5px] font-medium transition-colors"
                style={{
                  backgroundColor: active ? "var(--bg-surface)" : "transparent",
                  color: active ? "var(--text-primary)" : "var(--text-muted)",
                }}
              >
                <Icon className="h-3.5 w-3.5" />
                {opt.label}
              </button>
            );
          })}
        </div>
      </section>

      {/* Background & Startup */}
      <section className="surface-card space-y-4 rounded-xl p-5">
        <div className="flex items-center gap-2">
          <Power className="h-4.5 w-4.5" style={{ color: "var(--accent-primary)" }} />
          <h2 className="text-[14px] font-semibold">后台与启动行为</h2>
        </div>

        <div className="space-y-2.5">
          <ToggleRow
            title="开机自启动"
            description="写入/删除当前用户注册表 Run 项，无需管理员权限"
            checked={autoStartOnBoot}
            onChange={setAutoStartOnBoot}
          />
          <ToggleRow
            title="开机静默到托盘"
            description="启动时隐藏主窗口直接驻留托盘，自启动命令附带 --silent"
            checked={startMinimized}
            onChange={setStartMinimized}
          />
          <ToggleRow
            title="关闭窗口时最小化到托盘"
            description="仅托盘菜单「退出」才真正结束进程"
            checked={closeToTray}
            onChange={setCloseToTray}
          />
          <ToggleRow
            title="自动启动本地 IPC 服务"
            description="仅绑定 127.0.0.1 随机端口并写入 ipc.json，作为后台 Steam 伴随服务时建议开启"
            checked={autoIpc}
            onChange={setAutoIpc}
          />
          <ToggleRow
            title="允许游戏唤醒切页"
            description="游戏通过 OPGM_IPC_* / ipc.json 请求 /v1/ui/focus 时恢复主窗口并切到指定页面"
            checked={autoFocusOnRequest}
            onChange={setAutoFocusOnRequest}
          />
          <ToggleRow
            title="跟随游戏启动"
            description="启动游戏时自动确保 IPC 运行并注入 OPGM_IPC_URL / OPGM_IPC_TOKEN 环境变量"
            checked={followGameLaunch}
            onChange={setFollowGameLaunch}
          />
        </div>

        {/* Autostart registry status */}
        <div className="surface-inset space-y-3 rounded-lg p-4 text-[12px]">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1.5 font-semibold">
              <RotateCw className="h-3.5 w-3.5" style={{ color: "var(--accent-primary)" }} />
              开机自启动状态
            </span>
            <div className="flex flex-wrap items-center gap-2">
              <StatusBadge tone={autostartTone}>
                {!autostartStatus
                  ? "读取中"
                  : !autostartStatus.supported
                    ? "不支持"
                    : autostartStatus.enabled
                      ? "已启用"
                      : "未启用"}
              </StatusBadge>
              {autostartStatus?.enabled && (
                <StatusBadge tone={autostartStatus.exe_matches ? "ok" : "warn"}>
                  {autostartStatus.exe_matches ? "路径一致" : "路径不一致"}
                </StatusBadge>
              )}
              <button
                type="button"
                onClick={() => void handleSyncAutostart()}
                disabled={syncingAutostart}
                className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1 text-[12px] font-medium"
              >
                <RotateCw className={`h-3.5 w-3.5 ${syncingAutostart ? "animate-spin" : ""}`} />
                {syncingAutostart ? "同步中..." : "同步启动路径"}
              </button>
            </div>
          </div>
          <div className="grid grid-cols-1 gap-2 md:grid-cols-2">
            <div>
              <div style={{ color: "var(--text-muted)" }}>当前可执行文件</div>
              <div className="mt-0.5 truncate font-mono">{autostartStatus?.current_exe ?? "--"}</div>
            </div>
            <div>
              <div style={{ color: "var(--text-muted)" }}>注册表启动命令</div>
              <div className="mt-0.5 truncate font-mono">
                {autostartStatus?.registered_command ?? "--"}
              </div>
            </div>
          </div>
          {showSyncHint && (
            <div
              className="rounded-md px-3 py-2 leading-relaxed"
              style={{ backgroundColor: "var(--status-warn-soft)", color: "var(--status-warn)" }}
            >
              如果移动了 opengmod-tools.exe 位置，点击「同步启动路径」可一键更新注册表启动命令。
            </div>
          )}
        </div>

        {/* Follow game launch */}
        <div className="surface-inset space-y-3 rounded-lg p-4 text-[12px]">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1.5 font-semibold">
              <Terminal className="h-3.5 w-3.5" style={{ color: "var(--accent-primary)" }} />
              跟随游戏启动说明
            </span>
            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                onClick={() => void handleCopyCommand()}
                disabled={!followInfo?.command_line}
                className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1 text-[12px] font-medium"
              >
                <Copy className="h-3.5 w-3.5" />
                复制启动命令
              </button>
              <button
                type="button"
                onClick={() => void handleCopyScript()}
                disabled={!followInfo?.script}
                className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1 text-[12px] font-medium"
              >
                <Copy className="h-3.5 w-3.5" />
                复制启动脚本
              </button>
              <button
                type="button"
                onClick={() => void handleLaunchCompanion()}
                disabled={launchingCompanion}
                className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-3 py-1 text-[12px] font-semibold"
              >
                <Play className="h-3.5 w-3.5" />
                {launchingCompanion ? "启动中..." : "启动 opengmod 并保持后台"}
              </button>
            </div>
          </div>

          {!followGameLaunch && (
            <div
              className="rounded-md px-3 py-2 leading-relaxed"
              style={{ backgroundColor: "var(--status-warn-soft)", color: "var(--status-warn)" }}
            >
              当前未启用跟随游戏启动，保存并勾选后生效
            </div>
          )}

          <div className="space-y-2.5">
            <div>
              <div style={{ color: "var(--text-muted)" }}>启动命令</div>
              <pre className="code-block mt-1 overflow-x-auto rounded-lg p-2.5 text-[11.5px]">
                {followInfo?.command_line ?? "--"}
              </pre>
            </div>
            <div className="grid grid-cols-1 gap-2 md:grid-cols-2">
              <div>
                <div style={{ color: "var(--text-muted)" }}>ipc.json 路径</div>
                <div className="mt-0.5 truncate font-mono">
                  {followInfo?.ipc_json_path ?? "--"}
                </div>
              </div>
              <div>
                <div style={{ color: "var(--text-muted)" }}>可执行文件</div>
                <div className="mt-0.5 truncate font-mono">{followInfo?.exe_path ?? "--"}</div>
              </div>
            </div>
            <div>
              <div style={{ color: "var(--text-muted)" }}>启动脚本（PowerShell）</div>
              <pre className="code-block mt-1 overflow-x-auto rounded-lg p-2.5 text-[11.5px]">
                {followInfo?.script ?? "--"}
              </pre>
            </div>
          </div>
        </div>

        {/* IPC & game connection status */}
        <div className="surface-inset space-y-3 rounded-lg p-4 text-[12px]">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1.5 font-semibold">
              <Radio className="h-3.5 w-3.5" style={{ color: "var(--accent-primary)" }} />
              当前 IPC 与游戏连接状态
            </span>
            <div className="flex flex-wrap items-center gap-2">
              <StatusBadge tone={ipcRunning ? "ok" : "neutral"}>
                {ipcRunning && ipcAddress ? `IPC 监听中 ${ipcAddress}` : "IPC 未启动"}
              </StatusBadge>
              <StatusBadge tone={gameConnected ? "ok" : "neutral"}>
                {gameConnected ? "游戏连接：已连接" : "游戏连接：未连接"}
              </StatusBadge>
            </div>
          </div>
          <div className="grid grid-cols-1 gap-2 md:grid-cols-2">
            <div>
              <div style={{ color: "var(--text-muted)" }}>IPC 地址</div>
              <div className="mt-0.5 truncate font-mono">{ipcAddress ?? "--"}</div>
            </div>
            <div>
              <div style={{ color: "var(--text-muted)" }}>最近请求时间</div>
              <div className="mt-0.5 tabular-nums">
                {formatTimestamp(gameConnection?.last_seen_at)}
              </div>
            </div>
            <div className="md:col-span-2">
              <div style={{ color: "var(--text-muted)" }}>客户端标识</div>
              <div className="mt-0.5 truncate font-mono">
                {gameConnection?.client_user_agent ?? "--"}
              </div>
            </div>
          </div>
          <p className="leading-relaxed" style={{ color: "var(--text-secondary)" }}>
            {gameConnected
              ? "游戏已通过 ipc.json / OPGM_IPC_* 接入本地 IPC 服务，可接收导航与通知事件。"
              : "尚未检测到游戏接入。启动游戏并注入 OPGM_IPC_URL / OPGM_IPC_TOKEN 后，将在此显示连接与请求状态。"}
          </p>
        </div>
      </section>

      {/* Developer & Android seam */}
      <section className="surface-card space-y-4 rounded-xl p-5">
        <div className="flex items-center gap-2">
          <Smartphone className="h-4.5 w-4.5" style={{ color: "var(--accent-primary)" }} />
          <h2 className="text-[14px] font-semibold">开发者与 Android 集成</h2>
        </div>

        <div className="space-y-2.5">
          <ToggleRow
            title="开发者模式"
            description="启用额外调试信息展示及开发向启动参数（默认 -branch dev）"
            checked={devMode}
            onChange={setDevMode}
          />
        </div>

        <div className="surface-inset space-y-2 rounded-lg p-4 text-[12px]">
          <span className="inline-flex items-center gap-1.5 font-semibold">
            <Smartphone className="h-3.5 w-3.5" style={{ color: "var(--accent-primary)" }} />
            Android 集成接缝
          </span>
          <p className="leading-relaxed" style={{ color: "var(--text-secondary)" }}>
            核心层 <code className="font-mono">opengmod-core</code> 与{" "}
            <code className="font-mono">opengmod-steam</code> 与 Tauri 桌面外壳解耦，并通过{" "}
            <code className="font-mono">crates/opengmod-android-ffi</code> 提供 C ABI / JNI 接缝与{" "}
            <code className="font-mono">ANDROID_INTEGRATION.md</code> 集成文档，供{" "}
            <code className="font-mono">srceng-launcher_cn</code> 后续按需接入（Android 端不使用
            NTFS Junction）。
          </p>
        </div>
      </section>
    </div>
  );
}
