import { useMemo, useState } from "react";
import {
  Search,
  RefreshCw,
  AlertTriangle,
  Link2,
  FileArchive,
  Save,
  Plus,
  Trash2,
  FolderOpen,
} from "lucide-react";
import { api } from "../api/client";
import type {
  AddonEntry,
  AddonSource,
  ConflictReport,
  GmaInfo,
  MountCfg,
  MountCfgEntry,
} from "../types/models";
import { formatBytes } from "../utils/format";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";
import { GmaDrawer } from "../components/GmaDrawer";

interface AddonsPageProps {
  addons: AddonEntry[];
  conflicts: ConflictReport;
  mountCfg: MountCfg | null;
  onRefresh: () => Promise<void>;
  onNotify: (tone: "ok" | "err" | "info", message: string) => void;
}

const SOURCE_LABELS: Record<AddonSource, string> = {
  LocalFolder: "addons 文件夹",
  LocalGma: "addons .gma",
  ContentGarrysMod: "content/garrysmod",
  ContentWorkshop: "content/workshop",
};

export function AddonsPage({
  addons,
  conflicts,
  mountCfg,
  onRefresh,
  onNotify,
}: AddonsPageProps) {
  const [tab, setTab] = useState<"list" | "conflicts" | "mount">("list");
  const [search, setSearch] = useState("");
  const [sourceFilter, setSourceFilter] = useState<string>("all");
  const [statusFilter, setStatusFilter] = useState<string>("all");
  const [busyId, setBusyId] = useState<string | null>(null);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [drawerLoading, setDrawerLoading] = useState(false);
  const [drawerError, setDrawerError] = useState<string | null>(null);
  const [drawerInfo, setDrawerInfo] = useState<GmaInfo | null>(null);

  const [mountEntries, setMountEntries] = useState<MountCfgEntry[]>(
    mountCfg?.entries ?? []
  );
  const [newKey, setNewKey] = useState("");
  const [newPath, setNewPath] = useState("");
  const [savingMount, setSavingMount] = useState(false);

  const totalConflicts =
    conflicts.duplicate_workshop_ids.length +
    conflicts.broken_links.length +
    conflicts.overlapping_paths.length;

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return addons.filter((a) => {
      if (sourceFilter !== "all" && a.source !== sourceFilter) return false;
      if (statusFilter === "enabled" && !a.enabled) return false;
      if (statusFilter === "disabled" && a.enabled) return false;
      if (statusFilter === "broken" && !a.broken_link) return false;
      if (
        q &&
        !`${a.name} ${a.workshop_id ?? ""} ${a.author ?? ""} ${a.path}`
          .toLowerCase()
          .includes(q)
      ) {
        return false;
      }
      return true;
    });
  }, [addons, search, sourceFilter, statusFilter]);

  const handleToggle = async (addon: AddonEntry) => {
    setBusyId(addon.id);
    try {
      const res = await api.setAddonEnabled(addon.id, !addon.enabled);
      await onRefresh();
      onNotify(
        "ok",
        `已${res.enabled ? "启用" : "禁用"} ${addon.name}（更新 ${res.updated_file}）`
      );
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleInspectGma = async (addon: AddonEntry) => {
    const target = addon.gma_path || (addon.path.endsWith(".gma") ? addon.path : null);
    if (!target) {
      onNotify("info", "该插件为目录形式，不含可检视的 .gma / _legacy.bin 文件");
      return;
    }
    setDrawerOpen(true);
    setDrawerLoading(true);
    setDrawerError(null);
    setDrawerInfo(null);
    try {
      const info = await api.getGmaInfo(target);
      setDrawerInfo(info);
    } catch (err) {
      setDrawerError(String(err));
    } finally {
      setDrawerLoading(false);
    }
  };

  const handleAddMount = () => {
    if (!newKey.trim() || !newPath.trim()) return;
    setMountEntries((prev) => [
      ...prev,
      { key: newKey.trim(), path: newPath.trim(), exists: true },
    ]);
    setNewKey("");
    setNewPath("");
  };

  const handleSaveMount = async () => {
    setSavingMount(true);
    try {
      await api.saveMountCfg(mountEntries);
      await onRefresh();
      onNotify("ok", "已保存 garrysmod/cfg/mount.cfg");
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setSavingMount(false);
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="插件管理"
        subtitle="统一管理 addons、content/garrysmod 与 content/workshop/garrysmod，只读检视 GMA 归档与冲突。"
        actions={
          <button
            type="button"
            onClick={() => void onRefresh()}
            className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12.5px] font-medium"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            重新扫描
          </button>
        }
      />

      {/* Tabs */}
      <div
        className="inline-flex rounded-lg border p-0.5"
        style={{
          backgroundColor: "var(--bg-surface-2)",
          borderColor: "var(--border-subtle)",
        }}
      >
        <button
          type="button"
          onClick={() => setTab("list")}
          className="rounded-md px-3.5 py-1.5 text-[12.5px] font-medium"
          style={{
            backgroundColor: tab === "list" ? "var(--bg-surface)" : "transparent",
            color: tab === "list" ? "var(--text-primary)" : "var(--text-muted)",
          }}
        >
          插件列表 ({addons.length})
        </button>
        <button
          type="button"
          onClick={() => setTab("conflicts")}
          className="inline-flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-[12.5px] font-medium"
          style={{
            backgroundColor: tab === "conflicts" ? "var(--bg-surface)" : "transparent",
            color: tab === "conflicts" ? "var(--text-primary)" : "var(--text-muted)",
          }}
        >
          冲突检测
          {totalConflicts > 0 && (
            <StatusBadge tone="warn">{totalConflicts}</StatusBadge>
          )}
        </button>
        <button
          type="button"
          onClick={() => {
            setMountEntries(mountCfg?.entries ?? []);
            setTab("mount");
          }}
          className="rounded-md px-3.5 py-1.5 text-[12.5px] font-medium"
          style={{
            backgroundColor: tab === "mount" ? "var(--bg-surface)" : "transparent",
            color: tab === "mount" ? "var(--text-primary)" : "var(--text-muted)",
          }}
        >
          挂载配置 (mount.cfg)
        </button>
      </div>

      {tab === "list" && (
        <div className="space-y-4">
          {/* Filters */}
          <div className="surface-card flex flex-wrap items-center gap-3 rounded-xl p-3">
            <div className="relative min-w-56 flex-1">
              <Search
                className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2"
                style={{ color: "var(--text-muted)" }}
              />
              <input
                type="text"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder="搜索名称、工坊 ID、作者或路径..."
                className="ui-input w-full py-1.5 pr-3 pl-8 text-[12.5px]"
              />
            </div>
            <select
              value={sourceFilter}
              onChange={(e) => setSourceFilter(e.target.value)}
              className="ui-input px-3 py-1.5 text-[12.5px]"
            >
              <option value="all">全部来源</option>
              <option value="LocalFolder">addons 文件夹</option>
              <option value="LocalGma">addons .gma</option>
              <option value="ContentGarrysMod">content/garrysmod</option>
              <option value="ContentWorkshop">content/workshop</option>
            </select>
            <select
              value={statusFilter}
              onChange={(e) => setStatusFilter(e.target.value)}
              className="ui-input px-3 py-1.5 text-[12.5px]"
            >
              <option value="all">全部状态</option>
              <option value="enabled">仅已启用</option>
              <option value="disabled">仅已禁用</option>
              <option value="broken">仅失效链接</option>
            </select>
          </div>

          {/* Unified Table */}
          <div className="surface-card overflow-x-auto rounded-xl">
            <table className="w-full text-left text-[12.5px]">
              <thead style={{ backgroundColor: "var(--bg-surface-2)", color: "var(--text-muted)" }}>
                <tr>
                  <th className="w-16 px-4 py-2.5 font-medium">状态</th>
                  <th className="px-4 py-2.5 font-medium">名称 / 链接信息</th>
                  <th className="px-4 py-2.5 font-medium">来源</th>
                  <th className="px-4 py-2.5 font-medium">工坊 ID</th>
                  <th className="px-4 py-2.5 text-right font-medium">大小</th>
                  <th className="w-28 px-4 py-2.5 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody>
                {filtered.length === 0 ? (
                  <tr>
                    <td
                      colSpan={6}
                      className="px-4 py-10 text-center"
                      style={{ color: "var(--text-muted)" }}
                    >
                      没有匹配的插件记录
                    </td>
                  </tr>
                ) : (
                  filtered.map((addon) => (
                    <tr
                      key={addon.id}
                      onClick={() => void handleInspectGma(addon)}
                      className="cursor-pointer border-t transition-colors hover:bg-[var(--bg-surface-hover)]"
                      style={{ borderColor: "var(--border-subtle)" }}
                    >
                      <td
                        className="px-4 py-2.5"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <button
                          type="button"
                          disabled={busyId === addon.id}
                          onClick={() => void handleToggle(addon)}
                          className={`relative h-5 w-9 rounded-full transition-colors ${
                            addon.enabled
                              ? "bg-[var(--accent-primary)]"
                              : "bg-[var(--border-strong)]"
                          }`}
                          title={addon.enabled ? "点击禁用" : "点击启用"}
                        >
                          <span
                            className={`absolute top-0.5 h-4 w-4 rounded-full bg-white transition-transform ${
                              addon.enabled ? "left-4.5" : "left-0.5"
                            }`}
                          />
                        </button>
                      </td>
                      <td className="px-4 py-2.5">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="font-medium">{addon.name}</span>
                          {addon.is_legacy_bin && (
                            <StatusBadge tone="amber">Legacy BIN</StatusBadge>
                          )}
                          {addon.broken_link && (
                            <StatusBadge tone="err">
                              <AlertTriangle className="h-3 w-3" />
                              失效链接
                            </StatusBadge>
                          )}
                          {addon.is_link && !addon.broken_link && (
                            <StatusBadge tone="accent">
                              <Link2 className="h-3 w-3" />
                              Junction
                            </StatusBadge>
                          )}
                        </div>
                        {addon.link_target && (
                          <div
                            className="mt-0.5 truncate font-mono text-[11px]"
                            style={{
                              color: addon.broken_link
                                ? "var(--status-err)"
                                : "var(--text-muted)",
                            }}
                          >
                            -&gt; {addon.link_target}
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-2.5">
                        <StatusBadge tone="neutral">
                          {SOURCE_LABELS[addon.source]}
                        </StatusBadge>
                      </td>
                      <td className="px-4 py-2.5 font-mono text-[12px]" style={{ color: "var(--text-secondary)" }}>
                        {addon.workshop_id ?? "--"}
                      </td>
                      <td className="px-4 py-2.5 text-right tabular-nums" style={{ color: "var(--text-secondary)" }}>
                        {formatBytes(addon.size_bytes)}
                      </td>
                      <td
                        className="px-4 py-2.5 text-right"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <div className="inline-flex items-center gap-1">
                          {(addon.gma_path || addon.path.endsWith(".gma")) && (
                            <button
                              type="button"
                              onClick={() => void handleInspectGma(addon)}
                              className="btn-ghost rounded-md p-1.5"
                              title="检视 GMA 归档"
                            >
                              <FileArchive className="h-3.5 w-3.5" />
                            </button>
                          )}
                          <button
                            type="button"
                            onClick={() => void api.openPath(addon.path)}
                            className="btn-ghost rounded-md p-1.5"
                            title="打开位置"
                          >
                            <FolderOpen className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        </div>
      )}

      {tab === "conflicts" && (
        <div className="space-y-4">
          <section className="surface-card rounded-xl p-5">
            <h3 className="mb-3 text-[13.5px] font-semibold">
              重复工坊 ID ({conflicts.duplicate_workshop_ids.length})
            </h3>
            {conflicts.duplicate_workshop_ids.length === 0 ? (
              <div className="text-[12.5px]" style={{ color: "var(--text-muted)" }}>
                未发现重复的工坊 ID。
              </div>
            ) : (
              <div className="space-y-2.5">
                {conflicts.duplicate_workshop_ids.map((dup) => (
                  <div key={dup.workshop_id} className="surface-inset rounded-lg p-3">
                    <div className="flex items-center gap-2">
                      <StatusBadge tone="warn" mono>
                        ID {dup.workshop_id}
                      </StatusBadge>
                      <span className="text-[12px]" style={{ color: "var(--text-secondary)" }}>
                        共 {dup.paths.length} 处副本
                      </span>
                    </div>
                    <ul className="mt-2 space-y-1 font-mono text-[11.5px]" style={{ color: "var(--text-muted)" }}>
                      {dup.paths.map((p) => (
                        <li key={p}>{p}</li>
                      ))}
                    </ul>
                  </div>
                ))}
              </div>
            )}
          </section>

          <section className="surface-card rounded-xl p-5">
            <h3 className="mb-3 text-[13.5px] font-semibold">
              失效链接 ({conflicts.broken_links.length})
            </h3>
            {conflicts.broken_links.length === 0 ? (
              <div className="text-[12.5px]" style={{ color: "var(--text-muted)" }}>
                所有 Junction / 符号链接目标均有效。
              </div>
            ) : (
              <div className="space-y-2">
                {conflicts.broken_links.map((item) => (
                  <div key={item.id} className="surface-inset rounded-lg p-3 text-[12px]">
                    <div className="font-medium" style={{ color: "var(--status-err)" }}>
                      {item.name}
                    </div>
                    <div className="mt-0.5 font-mono text-[11.5px]" style={{ color: "var(--text-muted)" }}>
                      目标不存在：{item.link_target}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </section>

          <section className="surface-card rounded-xl p-5">
            <h3 className="mb-3 text-[13.5px] font-semibold">
              重叠资源路径 ({conflicts.overlapping_paths.length})
            </h3>
            {conflicts.overlapping_paths.length === 0 ? (
              <div className="text-[12.5px]" style={{ color: "var(--text-muted)" }}>
                已启用插件之间未检测到文件路径重叠。
              </div>
            ) : (
              <div className="space-y-2">
                {conflicts.overlapping_paths.map((ov) => (
                  <div key={ov.relative_path} className="surface-inset rounded-lg p-3">
                    <div className="font-mono text-[12px] font-medium">
                      {ov.relative_path}
                    </div>
                    <div className="mt-1 flex flex-wrap gap-1.5">
                      {ov.addon_names.map((n) => (
                        <StatusBadge key={n} tone="warn">
                          {n}
                        </StatusBadge>
                      ))}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </section>
        </div>
      )}

      {tab === "mount" && (
        <section className="surface-card space-y-4 rounded-xl p-5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h3 className="text-[14px] font-semibold">外部游戏资源挂载（mount.cfg）</h3>
              <div className="font-mono text-[11.5px]" style={{ color: "var(--text-muted)" }}>
                {mountCfg?.file_path ?? "garrysmod/cfg/mount.cfg"}
              </div>
            </div>
            <button
              type="button"
              onClick={() => void handleSaveMount()}
              disabled={savingMount}
              className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
            >
              <Save className="h-3.5 w-3.5" />
              {savingMount ? "保存中..." : "保存 mount.cfg"}
            </button>
          </div>

          <div className="space-y-2">
            {mountEntries.map((entry, idx) => (
              <div
                key={`${entry.key}-${idx}`}
                className="surface-inset flex flex-wrap items-center gap-2 rounded-lg p-2.5"
              >
                <input
                  type="text"
                  value={entry.key}
                  onChange={(e) =>
                    setMountEntries((prev) =>
                      prev.map((item, i) =>
                        i === idx ? { ...item, key: e.target.value } : item
                      )
                    )
                  }
                  className="ui-input w-32 px-2.5 py-1 font-mono text-[12px]"
                />
                <input
                  type="text"
                  value={entry.path}
                  onChange={(e) =>
                    setMountEntries((prev) =>
                      prev.map((item, i) =>
                        i === idx ? { ...item, path: e.target.value } : item
                      )
                    )
                  }
                  className="ui-input min-w-60 flex-1 px-2.5 py-1 font-mono text-[12px]"
                />
                <StatusBadge tone={entry.exists ? "ok" : "warn"}>
                  {entry.exists ? "路径存在" : "未找到"}
                </StatusBadge>
                <button
                  type="button"
                  onClick={() =>
                    setMountEntries((prev) => prev.filter((_, i) => i !== idx))
                  }
                  className="btn-ghost rounded-md p-1.5"
                  title="移除条目"
                >
                  <Trash2 className="h-3.5 w-3.5" style={{ color: "var(--status-err)" }} />
                </button>
              </div>
            ))}
          </div>

          <div className="flex flex-wrap items-center gap-2 border-t pt-3" style={{ borderColor: "var(--border-subtle)" }}>
            <input
              type="text"
              value={newKey}
              onChange={(e) => setNewKey(e.target.value)}
              placeholder="键名 (如 cstrike)"
              className="ui-input w-36 px-2.5 py-1.5 font-mono text-[12px]"
            />
            <input
              type="text"
              value={newPath}
              onChange={(e) => setNewPath(e.target.value)}
              placeholder="目标资源目录绝对路径"
              className="ui-input min-w-60 flex-1 px-2.5 py-1.5 font-mono text-[12px]"
            />
            <button
              type="button"
              onClick={handleAddMount}
              disabled={!newKey.trim() || !newPath.trim()}
              className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12.5px] font-medium"
            >
              <Plus className="h-3.5 w-3.5" />
              添加
            </button>
          </div>
        </section>
      )}

      <GmaDrawer
        open={drawerOpen}
        loading={drawerLoading}
        error={drawerError}
        info={drawerInfo}
        onClose={() => setDrawerOpen(false)}
        onOpenFolder={(p) => void api.openPath(p)}
      />
    </div>
  );
}
