import { useState } from "react";
import { Save, FolderSearch, Sun, Moon, Monitor, Smartphone, Radio } from "lucide-react";
import { api } from "../api/client";
import type { AppConfig, IpcStatus, ThemeMode } from "../types/models";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";

interface SettingsPageProps {
  config: AppConfig;
  ipcStatus: IpcStatus;
  theme: ThemeMode;
  resolvedTheme: "dark" | "light";
  onSetTheme: (next: ThemeMode) => void;
  onSaveConfig: (next: AppConfig) => Promise<void>;
  onNotify: (tone: "ok" | "err" | "info", message: string) => void;
}

export function SettingsPage({
  config,
  ipcStatus,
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
  const [autoIpc, setAutoIpc] = useState(config.auto_start_ipc);
  const [saving, setSaving] = useState(false);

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
        auto_start_ipc: autoIpc,
        theme,
      });
      onNotify("ok", "设置已保存");
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="设置"
        subtitle="配置游戏安装目录、可选本机 Steam 复用路径、外观主题与开发者 / Android 集成选项。"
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

      {/* Developer & Android seam */}
      <section className="surface-card space-y-4 rounded-xl p-5">
        <div className="flex items-center gap-2">
          <Smartphone className="h-4.5 w-4.5" style={{ color: "var(--accent-primary)" }} />
          <h2 className="text-[14px] font-semibold">开发者与 Android 集成</h2>
        </div>

        <div className="space-y-2.5">
          <label className="surface-inset flex cursor-pointer items-center justify-between rounded-lg p-3.5">
            <div>
              <div className="text-[13px] font-medium">开发者模式</div>
              <div className="text-[11.5px]" style={{ color: "var(--text-muted)" }}>
                启用额外调试信息展示及开发向启动参数（默认 -branch dev）
              </div>
            </div>
            <input
              type="checkbox"
              checked={devMode}
              onChange={(e) => setDevMode(e.target.checked)}
              className="h-4 w-4 accent-[var(--accent-primary)]"
            />
          </label>

          <label className="surface-inset flex cursor-pointer items-center justify-between rounded-lg p-3.5">
            <div>
              <div className="text-[13px] font-medium">启动时自动开启本地 IPC 服务</div>
              <div className="text-[11.5px]" style={{ color: "var(--text-muted)" }}>
                仅绑定 127.0.0.1 随机端口，供引擎与调试工具通过 Bearer Token 调用
              </div>
            </div>
            <input
              type="checkbox"
              checked={autoIpc}
              onChange={(e) => setAutoIpc(e.target.checked)}
              className="h-4 w-4 accent-[var(--accent-primary)]"
            />
          </label>
        </div>

        <div className="surface-inset space-y-2 rounded-lg p-4 text-[12px]">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1.5 font-semibold">
              <Radio className="h-3.5 w-3.5" style={{ color: "var(--accent-primary)" }} />
              当前 IPC 状态
            </span>
            <StatusBadge tone={ipcStatus.running ? "ok" : "neutral"}>
              {ipcStatus.running ? `监听中 ${ipcStatus.bind_addr}` : "未启动"}
            </StatusBadge>
          </div>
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
