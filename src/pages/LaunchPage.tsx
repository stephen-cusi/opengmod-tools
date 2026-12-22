import { useEffect, useMemo, useState } from "react";
import { Play, Square, Plus, Trash2, Copy, Save, Terminal } from "lucide-react";
import type {
  AppConfig,
  DxvkConf,
  GameLayout,
  LaunchProfile,
  RunningGameInfo,
} from "../types/models";
import { buildFullCommandLine, formatDuration } from "../utils/format";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";

interface LaunchPageProps {
  config: AppConfig;
  layout: GameLayout | null;
  dxvk: DxvkConf | null;
  runningGame: RunningGameInfo;
  onSaveConfig: (next: AppConfig) => Promise<void>;
  onLaunch: (profile: LaunchProfile) => Promise<void>;
  onStop: () => Promise<void>;
  onSaveDxvk: (rawContent: string) => Promise<void>;
  onNotify: (tone: "ok" | "err" | "info", message: string) => void;
}

type BooleanFlagKey =
  | "windowed"
  | "noborder"
  | "novid"
  | "console"
  | "condebug"
  | "nocrashdialog"
  | "nosteam"
  | "insecure"
  | "nomouse"
  | "nojoy"
  | "nosound";

const FLAG_GROUPS: Array<{
  title: string;
  flags: Array<{
    key: BooleanFlagKey;
    label: string;
    arg: string;
    hint: string;
  }>;
}> = [
  {
    title: "显示与窗口",
    flags: [
      { key: "windowed", label: "窗口模式", arg: "-windowed", hint: "以窗口形式启动" },
      { key: "noborder", label: "无边框", arg: "-noborder", hint: "隐藏窗口标题栏" },
      { key: "novid", label: "跳过开场动画", arg: "-novid", hint: "加速进入主菜单" },
    ],
  },
  {
    title: "调试与日志",
    flags: [
      { key: "console", label: "启用控制台", arg: "-console", hint: "启动后打开控制台" },
      { key: "condebug", label: "写入控制台日志", arg: "-condebug", hint: "记录 console.log" },
      { key: "nocrashdialog", label: "禁用崩溃弹窗", arg: "-nocrashdialog", hint: "避免弹窗阻塞自动化" },
    ],
  },
  {
    title: "Steam 与输入",
    flags: [
      { key: "nosteam", label: "离线 NoSteam", arg: "-nosteam", hint: "不连接 Steam 客户端" },
      { key: "insecure", label: "非安全模式", arg: "-insecure", hint: "本地调试/未签名模块推荐" },
      { key: "nojoy", label: "禁用手柄", arg: "-nojoy", hint: "减少初始化开销" },
      { key: "nomouse", label: "禁用鼠标捕获", arg: "-nomouse", hint: "仅限特殊调试场景" },
      { key: "nosound", label: "静音启动", arg: "-nosound", hint: "禁用音频输出" },
    ],
  },
];

export function LaunchPage({
  config,
  layout,
  dxvk,
  runningGame,
  onSaveConfig,
  onLaunch,
  onStop,
  onSaveDxvk,
  onNotify,
}: LaunchPageProps) {
  const [selectedId, setSelectedId] = useState(config.active_profile_id);
  const [draft, setDraft] = useState<LaunchProfile | null>(() => {
    const found =
      config.profiles.find((p) => p.id === config.active_profile_id) ?? config.profiles[0];
    return found ? { ...found } : null;
  });
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    const found = config.profiles.find((p) => p.id === selectedId) ?? config.profiles[0];
    if (found) {
      setSelectedId(found.id);
      setDraft({ ...found });
    }
  }, [selectedId, config.profiles]);

  const activeInstance =
    config.instances.find((i) => i.id === config.active_instance_id) ?? config.instances[0];
  const executable = activeInstance?.executable || layout?.executable || "hl2_launcher.exe";

  const commandLine = useMemo(
    () => (draft ? buildFullCommandLine(executable, draft) : ""),
    [executable, draft]
  );

  const updateDraft = <K extends keyof LaunchProfile>(key: K, value: LaunchProfile[K]) => {
    setDraft((prev) => (prev ? { ...prev, [key]: value } : prev));
  };

  const handleSave = async () => {
    if (!draft) return;
    setSaving(true);
    try {
      const profiles = config.profiles.map((p) => (p.id === draft.id ? draft : p));
      await onSaveConfig({ ...config, active_profile_id: draft.id, profiles });
      onNotify("ok", `已保存启动配置「${draft.name}」`);
    } finally {
      setSaving(false);
    }
  };

  const handleAddProfile = async () => {
    const id = `profile-${Date.now()}`;
    const newProfile: LaunchProfile = {
      id,
      name: `新建配置 ${config.profiles.length + 1}`,
      branch: "dev",
      windowed: true,
      noborder: false,
      width: 1280,
      height: 720,
      novid: true,
      console: true,
      condebug: false,
      nocrashdialog: true,
      nosteam: false,
      insecure: true,
      nomouse: false,
      nojoy: true,
      nosound: false,
      map: "",
      mat_picmip: null,
      extra_args: "",
    };
    await onSaveConfig({
      ...config,
      active_profile_id: id,
      profiles: [...config.profiles, newProfile],
    });
    setSelectedId(id);
    onNotify("ok", "已创建新的启动配置");
  };

  const handleDeleteProfile = async (id: string) => {
    if (config.profiles.length <= 1) {
      onNotify("err", "至少需要保留一个启动配置");
      return;
    }
    const remaining = config.profiles.filter((p) => p.id !== id);
    await onSaveConfig({
      ...config,
      active_profile_id: remaining[0].id,
      profiles: remaining,
    });
    setSelectedId(remaining[0].id);
    onNotify("info", "已删除启动配置");
  };

  const handleToggleDxvkFps = async () => {
    if (!dxvk) return;
    const lines = dxvk.raw_content.split(/\r?\n/);
    const idx = lines.findIndex((line) => /^\s*dxvk\.hud\s*=/.test(line));
    if (dxvk.hud_fps_enabled) {
      if (idx >= 0) lines.splice(idx, 1);
    } else if (idx >= 0) {
      lines[idx] = "dxvk.hud = fps";
    } else {
      lines.push("dxvk.hud = fps");
    }
    await onSaveDxvk(lines.filter((l, i, arr) => i < arr.length - 1 || l !== "").join("\n") + "\n");
    onNotify("ok", dxvk.hud_fps_enabled ? "已关闭 DXVK FPS HUD" : "已开启 dxvk.hud = fps");
  };

  const handleCopyCommand = async () => {
    try {
      await navigator.clipboard.writeText(commandLine);
      onNotify("ok", "已复制完整启动命令行");
    } catch {
      onNotify("err", "复制失败，请手动选中复制");
    }
  };

  if (!draft) return null;

  return (
    <div className="space-y-5">
      <PageHeader
        title="启动"
        subtitle="管理多套启动参数预设、DXVK 覆盖层开关，并实时预览完整命令行。"
        actions={
          <>
            {runningGame.running ? (
              <button
                type="button"
                onClick={() => void onStop()}
                className="btn-danger inline-flex items-center gap-1.5 rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
              >
                <Square className="h-3.5 w-3.5 fill-current" />
                停止（PID {runningGame.pid}）
              </button>
            ) : (
              <button
                type="button"
                onClick={() => void onLaunch(draft)}
                className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
              >
                <Play className="h-3.5 w-3.5 fill-current" />
                启动游戏
              </button>
            )}
          </>
        }
      />

      {/* Running status strip */}
      {runningGame.running && (
        <div
          className="surface-card flex flex-wrap items-center justify-between gap-3 rounded-xl px-4 py-3"
          style={{ borderColor: "rgba(52, 211, 153, 0.35)" }}
        >
          <div className="flex items-center gap-2.5">
            <StatusBadge tone="ok">运行中</StatusBadge>
            <span className="font-mono text-[12.5px] font-medium">
              PID {runningGame.pid}
            </span>
            <span style={{ color: "var(--text-muted)" }}>·</span>
            <span className="text-[12.5px] tabular-nums" style={{ color: "var(--text-secondary)" }}>
              运行时长 {formatDuration(runningGame.elapsed_seconds)}
            </span>
          </div>
          <span className="truncate font-mono text-[11.5px]" style={{ color: "var(--text-muted)" }}>
            {runningGame.executable}
          </span>
        </div>
      )}

      <div className="grid grid-cols-1 gap-5 lg:grid-cols-12">
        {/* Profile List */}
        <aside className="space-y-3 lg:col-span-3">
          <div className="surface-card rounded-xl p-3">
            <div className="mb-2 flex items-center justify-between px-1">
              <span className="text-[12px] font-semibold" style={{ color: "var(--text-secondary)" }}>
                启动预设
              </span>
              <button
                type="button"
                onClick={() => void handleAddProfile()}
                className="btn-ghost inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11.5px]"
              >
                <Plus className="h-3 w-3" />
                新建
              </button>
            </div>
            <div className="space-y-1">
              {config.profiles.map((p) => {
                const active = p.id === selectedId;
                return (
                  <div
                    key={p.id}
                    className="group flex items-center gap-1 rounded-lg px-2.5 py-2 text-[12.5px]"
                    style={{
                      backgroundColor: active ? "var(--accent-primary-soft)" : "transparent",
                      color: active ? "var(--accent-primary)" : "var(--text-primary)",
                    }}
                  >
                    <button
                      type="button"
                      onClick={() => setSelectedId(p.id)}
                      className="min-w-0 flex-1 text-left"
                    >
                      <div className="truncate font-medium">{p.name}</div>
                      <div
                        className="truncate font-mono text-[11px]"
                        style={{ color: "var(--text-muted)" }}
                      >
                        -branch {p.branch || "dev"} · {p.width}x{p.height}
                      </div>
                    </button>
                    {config.profiles.length > 1 && (
                      <button
                        type="button"
                        onClick={() => void handleDeleteProfile(p.id)}
                        className="rounded p-1 opacity-0 transition-opacity group-hover:opacity-80 hover:opacity-100"
                        title="删除配置"
                      >
                        <Trash2 className="h-3.5 w-3.5" style={{ color: "var(--status-err)" }} />
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
          </div>

          {/* DXVK Quick Toggle */}
          <div className="surface-card rounded-xl p-4">
            <div className="flex items-center justify-between gap-2">
              <div>
                <div className="text-[13px] font-semibold">DXVK FPS 覆盖层</div>
                <div className="mt-0.5 font-mono text-[11px]" style={{ color: "var(--text-muted)" }}>
                  dxvk.hud = fps
                </div>
              </div>
              <button
                type="button"
                onClick={() => void handleToggleDxvkFps()}
                disabled={!dxvk}
                className={`relative h-5.5 w-10 shrink-0 rounded-full transition-colors ${
                  dxvk?.hud_fps_enabled ? "bg-[var(--accent-primary)]" : "bg-[var(--border-strong)]"
                }`}
                aria-label="切换 DXVK FPS 显示"
              >
                <span
                  className={`absolute top-0.5 h-4.5 w-4.5 rounded-full bg-white transition-transform ${
                    dxvk?.hud_fps_enabled ? "left-5" : "left-0.5"
                  }`}
                />
              </button>
            </div>
            <p className="mt-2.5 text-[11.5px]" style={{ color: "var(--text-secondary)" }}>
              直接原子更新游戏根目录下的 dxvk.conf 文件。
            </p>
          </div>
        </aside>

        {/* Profile Editor */}
        <div className="space-y-4 lg:col-span-9">
          <div className="surface-card space-y-5 rounded-xl p-5">
            <div className="grid grid-cols-1 gap-4 md:grid-cols-3">
              <div className="md:col-span-2">
                <label className="mb-1 block text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                  配置名称
                </label>
                <input
                  type="text"
                  value={draft.name}
                  onChange={(e) => updateDraft("name", e.target.value)}
                  className="ui-input w-full px-3 py-1.5 text-[13px]"
                />
              </div>
              <div>
                <label className="mb-1 block text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                  分支参数 (-branch)
                </label>
                <input
                  type="text"
                  value={draft.branch}
                  onChange={(e) => updateDraft("branch", e.target.value)}
                  placeholder="dev"
                  className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
                />
              </div>
            </div>

            <div className="grid grid-cols-2 gap-4 md:grid-cols-4">
              <div>
                <label className="mb-1 block text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                  宽度 (-w)
                </label>
                <input
                  type="number"
                  value={draft.width}
                  onChange={(e) => updateDraft("width", Number(e.target.value) || 0)}
                  className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px] tabular-nums"
                />
              </div>
              <div>
                <label className="mb-1 block text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                  高度 (-h)
                </label>
                <input
                  type="number"
                  value={draft.height}
                  onChange={(e) => updateDraft("height", Number(e.target.value) || 0)}
                  className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px] tabular-nums"
                />
              </div>
              <div>
                <label className="mb-1 block text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                  启动地图 (+map)
                </label>
                <input
                  list="opengmod-maps"
                  type="text"
                  value={draft.map}
                  onChange={(e) => updateDraft("map", e.target.value)}
                  placeholder="留空进入主菜单"
                  className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
                />
                <datalist id="opengmod-maps">
                  {layout?.maps.map((m) => (
                    <option key={m} value={m} />
                  ))}
                </datalist>
              </div>
              <div>
                <label className="mb-1 block text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                  材质精度 (+mat_picmip)
                </label>
                <select
                  value={draft.mat_picmip === null ? "" : String(draft.mat_picmip)}
                  onChange={(e) =>
                    updateDraft(
                      "mat_picmip",
                      e.target.value === "" ? null : Number(e.target.value)
                    )
                  }
                  className="ui-input w-full px-3 py-1.5 text-[12.5px]"
                >
                  <option value="">默认</option>
                  <option value="-1">极高 (-1)</option>
                  <option value="0">高 (0)</option>
                  <option value="1">中 (1)</option>
                  <option value="2">低 (2)</option>
                </select>
              </div>
            </div>

            {/* Flag checkboxes */}
            <div className="space-y-4">
              {FLAG_GROUPS.map((group) => (
                <div key={group.title}>
                  <div
                    className="mb-2 text-[12px] font-semibold"
                    style={{ color: "var(--text-secondary)" }}
                  >
                    {group.title}
                  </div>
                  <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 xl:grid-cols-3">
                    {group.flags.map((flag) => {
                      const checked = Boolean(draft[flag.key]);
                      return (
                        <label
                          key={flag.key}
                          className="surface-inset flex cursor-pointer items-start gap-2.5 rounded-lg p-2.5 transition-colors hover:border-[var(--border-strong)]"
                          style={{
                            borderColor: checked ? "var(--accent-primary)" : undefined,
                          }}
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={(e) =>
                              updateDraft(flag.key, e.target.checked)
                            }
                            className="mt-0.5 h-3.5 w-3.5 accent-[var(--accent-primary)]"
                          />
                          <div className="min-w-0">
                            <div className="flex items-center gap-1.5 text-[12.5px] font-medium">
                              <span>{flag.label}</span>
                              <code
                                className="font-mono text-[10.5px]"
                                style={{ color: "var(--text-muted)" }}
                              >
                                {flag.arg}
                              </code>
                            </div>
                            <div className="text-[11px]" style={{ color: "var(--text-muted)" }}>
                              {flag.hint}
                            </div>
                          </div>
                        </label>
                      );
                    })}
                  </div>
                </div>
              ))}
            </div>

            <div>
              <label className="mb-1 block text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                附加命令行参数
              </label>
              <input
                type="text"
                value={draft.extra_args}
                onChange={(e) => updateDraft("extra_args", e.target.value)}
                placeholder="例如：-threads 4 +fps_max 120"
                className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
              />
            </div>

            <div className="flex justify-end">
              <button
                type="button"
                onClick={() => void handleSave()}
                disabled={saving}
                className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
              >
                <Save className="h-3.5 w-3.5" />
                {saving ? "保存中..." : "保存当前预设"}
              </button>
            </div>
          </div>

          {/* Live Command Line Preview */}
          <div className="surface-card rounded-xl p-4">
            <div className="mb-2 flex items-center justify-between">
              <div className="flex items-center gap-2 text-[12.5px] font-semibold">
                <Terminal className="h-4 w-4" style={{ color: "var(--accent-primary)" }} />
                完整命令行预览
              </div>
              <button
                type="button"
                onClick={() => void handleCopyCommand()}
                className="btn-ghost inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-[11.5px]"
              >
                <Copy className="h-3 w-3" />
                复制
              </button>
            </div>
            <pre className="code-block overflow-x-auto rounded-lg p-3 text-[12px] leading-relaxed break-all whitespace-pre-wrap">
              {commandLine}
            </pre>
          </div>
        </div>
      </div>
    </div>
  );
}
