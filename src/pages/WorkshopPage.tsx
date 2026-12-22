import { useEffect, useState } from "react";
import {
  Lock,
  Search,
  Download,
  FolderSymlink,
  Trash2,
  ListChecks,
  CheckSquare,
  Square,
  RefreshCw,
} from "lucide-react";
import { api } from "../api/client";
import type {
  DownloadTask,
  SteamStatusResponse,
  WorkshopCollection,
  WorkshopItem,
} from "../types/models";
import { formatBytes } from "../utils/format";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";
import { EmptyState } from "../components/EmptyState";

interface WorkshopPageProps {
  steamStatus: SteamStatusResponse;
  steamInstallPath: string | null;
  onGoToSteam: () => void;
  onAddonsChanged: () => void;
  onNotify: (tone: "ok" | "err" | "info", message: string) => void;
}

export function WorkshopPage({
  steamStatus,
  steamInstallPath,
  onGoToSteam,
  onAddonsChanged,
  onNotify,
}: WorkshopPageProps) {
  const [tab, setTab] = useState<"online" | "local">("online");
  const [input, setInput] = useState("");
  const [items, setItems] = useState<WorkshopItem[]>([]);
  const [collection, setCollection] = useState<WorkshopCollection | null>(null);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [downloads, setDownloads] = useState<DownloadTask[]>([]);
  const [junctionId, setJunctionId] = useState("");
  const [junctionSource, setJunctionSource] = useState("");
  const [busy, setBusy] = useState(false);

  const loggedIn = steamStatus.logged_in;

  useEffect(() => {
    if (!loggedIn) return;
    void api
      .steamListDownloads()
      .then((tasks) => setDownloads(tasks))
      .catch(() => undefined);
  }, [loggedIn]);

  useEffect(() => {
    if (!junctionSource && steamInstallPath && /^\d+$/.test(junctionId.trim())) {
      setJunctionSource(
        `${steamInstallPath.replace(/[\\/]+$/, "")}\\steamapps\\workshop\\content\\4000\\${junctionId.trim()}`
      );
    }
  }, [junctionId, steamInstallPath, junctionSource]);

  const handleInspect = async () => {
    const trimmed = input.trim();
    if (!trimmed) return;
    setBusy(true);
    setCollection(null);
    try {
      const ids = await api.steamParseWorkshopInput(trimmed);
      if (ids.length === 0) {
        onNotify("err", "未能识别有效的工坊 ID 或 URL");
        return;
      }
      if (
        trimmed.toLowerCase().includes("collection") ||
        (ids.length === 1 && trimmed.includes("sharedfiles"))
      ) {
        try {
          const col = await api.steamGetCollectionInfo(ids[0]);
          if (col.items.length > 1) {
            setCollection(col);
            setItems(col.items);
            setSelectedIds(new Set(col.items.map((i) => i.published_file_id)));
            onNotify("ok", `已解析合集「${col.title}」，共 ${col.items.length} 项`);
            return;
          }
        } catch {
          // Fallback to single item lookup
        }
      }
      const results = await Promise.all(ids.map((id) => api.steamGetWorkshopInfo(id)));
      setItems(results);
      setSelectedIds(new Set(results.map((i) => i.published_file_id)));
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleEnqueueSelected = async () => {
    const ids = Array.from(selectedIds);
    if (ids.length === 0) return;
    setBusy(true);
    try {
      await api.steamEnqueueDownload(ids);
      const list = await api.steamListDownloads();
      setDownloads(list);
      onNotify("ok", `已将 ${ids.length} 个项目加入下载队列`);
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRefreshDownloads = async () => {
    try {
      setDownloads(await api.steamListDownloads());
    } catch (err) {
      onNotify("err", String(err));
    }
  };

  const handleCancel = async (taskId: string) => {
    try {
      setDownloads(await api.steamCancelDownload(taskId));
      onNotify("info", "已取消下载任务");
    } catch (err) {
      onNotify("err", String(err));
    }
  };

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const handleCreateJunction = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    try {
      const res = await api.createWorkshopJunction(junctionId.trim(), junctionSource.trim());
      onNotify("ok", res.message);
      onAddonsChanged();
      setJunctionId("");
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="创意工坊"
        subtitle="支持解析工坊 ID、链接、合集与批量列表，并提供本机 Steam 工坊目录 Junction 复用。"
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
          onClick={() => setTab("online")}
          className="inline-flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-[12.5px] font-medium"
          style={{
            backgroundColor: tab === "online" ? "var(--bg-surface)" : "transparent",
            color: tab === "online" ? "var(--text-primary)" : "var(--text-muted)",
          }}
        >
          <Download className="h-3.5 w-3.5" />
          在线工坊下载
        </button>
        <button
          type="button"
          onClick={() => setTab("local")}
          className="inline-flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-[12.5px] font-medium"
          style={{
            backgroundColor: tab === "local" ? "var(--bg-surface)" : "transparent",
            color: tab === "local" ? "var(--text-primary)" : "var(--text-muted)",
          }}
        >
          <FolderSymlink className="h-3.5 w-3.5" />
          本机 Steam 工坊复用
        </button>
      </div>

      {tab === "local" ? (
        <section className="surface-card space-y-4 rounded-xl p-5">
          <div>
            <h2 className="text-[14px] font-semibold">创建 NTFS Junction 复用本机已订阅工坊</h2>
            <p className="mt-1 text-[12.5px]" style={{ color: "var(--text-secondary)" }}>
              将本机 Steam 客户端下载的工坊目录链接到{" "}
              <code className="font-mono">content/workshop/garrysmod/&lt;id&gt;</code>，避免重复占用磁盘空间。
            </p>
          </div>
          <form onSubmit={handleCreateJunction} className="space-y-3">
            <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
              <div>
                <label className="mb-1 block text-[12px]" style={{ color: "var(--text-secondary)" }}>
                  工坊 ID（数字）
                </label>
                <input
                  type="text"
                  value={junctionId}
                  onChange={(e) => {
                    const nextId = e.target.value;
                    setJunctionId(nextId);
                    if (steamInstallPath && /^\d+$/.test(nextId.trim())) {
                      setJunctionSource(
                        `${steamInstallPath.replace(/[\\/]+$/, "")}\\steamapps\\workshop\\content\\4000\\${nextId.trim()}`
                      );
                    }
                  }}
                  placeholder="例如：104607228"
                  className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
                />
              </div>
              <div className="md:col-span-2">
                <label className="mb-1 block text-[12px]" style={{ color: "var(--text-secondary)" }}>
                  源目录（Steam workshop/content/4000/&lt;id&gt;）
                </label>
                <input
                  type="text"
                  value={junctionSource}
                  onChange={(e) => setJunctionSource(e.target.value)}
                  placeholder="C:\Program Files (x86)\Steam\steamapps\workshop\content\4000\104607228"
                  className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
                />
              </div>
            </div>
            <div className="flex justify-end">
              <button
                type="submit"
                disabled={busy || !/^\d+$/.test(junctionId.trim()) || !junctionSource.trim()}
                className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
              >
                <FolderSymlink className="h-3.5 w-3.5" />
                创建 Junction
              </button>
            </div>
          </form>
        </section>
      ) : !loggedIn ? (
        <EmptyState
          icon={Lock}
          tone="warn"
          title="未登录：在线工坊功能已锁定"
          description="请先前往 Steam 服务页面登录您的 Steam 账号，才能查询工坊元数据、解析合集并加入下载队列。如需复用本机已下载内容，可切换至「本机 Steam 工坊复用」标签。"
          action={
            <button
              type="button"
              onClick={onGoToSteam}
              className="btn-amber rounded-lg px-4 py-2 text-[12.5px] font-semibold"
            >
              前往 Steam 登录
            </button>
          }
        />
      ) : (
        <div className="space-y-5">
          {/* Input box */}
          <section className="surface-card space-y-3 rounded-xl p-5">
            <label className="block text-[13px] font-semibold">
              粘贴工坊 ID、单品链接、合集链接或批量 ID（支持换行/逗号/空格分隔）
            </label>
            <textarea
              rows={3}
              value={input}
              onChange={(e) => setInput(e.target.value)}
              placeholder={"示例：\n160250458\nhttps://steamcommunity.com/sharedfiles/filedetails/?id=104486597"}
              className="ui-input w-full resize-y px-3 py-2 font-mono text-[12.5px]"
            />
            <div className="flex items-center justify-between gap-3">
              <span className="text-[11.5px]" style={{ color: "var(--text-muted)" }}>
                所有元数据请求均通过账号门控校验
              </span>
              <button
                type="button"
                onClick={() => void handleInspect()}
                disabled={busy || !input.trim()}
                className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
              >
                <Search className="h-3.5 w-3.5" />
                {busy ? "解析中..." : "查询元数据"}
              </button>
            </div>
          </section>

          {/* Parsed items / collection checklist */}
          {items.length > 0 && (
            <section className="surface-card space-y-3 rounded-xl p-5">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="flex items-center gap-2">
                  <ListChecks className="h-4.5 w-4.5" style={{ color: "var(--accent-primary)" }} />
                  <h3 className="text-[14px] font-semibold">
                    {collection ? `合集：${collection.title}` : `已解析 ${items.length} 个工坊项目`}
                  </h3>
                </div>
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    onClick={() =>
                      setSelectedIds(
                        selectedIds.size === items.length
                          ? new Set()
                          : new Set(items.map((i) => i.published_file_id))
                      )
                    }
                    className="btn-ghost rounded-lg px-2.5 py-1 text-[12px]"
                  >
                    {selectedIds.size === items.length ? "取消全选" : "全选"}
                  </button>
                  <button
                    type="button"
                    onClick={() => void handleEnqueueSelected()}
                    disabled={busy || selectedIds.size === 0}
                    className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-[12.5px] font-semibold"
                  >
                    <Download className="h-3.5 w-3.5" />
                    下载选中 ({selectedIds.size})
                  </button>
                </div>
              </div>

              <div className="space-y-2">
                {items.map((item) => {
                  const checked = selectedIds.has(item.published_file_id);
                  return (
                    <div
                      key={item.published_file_id}
                      onClick={() => toggleSelect(item.published_file_id)}
                      className="surface-inset flex cursor-pointer items-start gap-3 rounded-lg p-3.5 transition-colors hover:border-[var(--border-strong)]"
                      style={{
                        borderColor: checked ? "var(--accent-primary)" : undefined,
                      }}
                    >
                      <div className="mt-0.5 shrink-0" style={{ color: checked ? "var(--accent-primary)" : "var(--text-muted)" }}>
                        {checked ? (
                          <CheckSquare className="h-4 w-4" />
                        ) : (
                          <Square className="h-4 w-4" />
                        )}
                      </div>
                      <div className="min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="text-[13.5px] font-semibold">{item.title}</span>
                          <StatusBadge tone="neutral" mono>
                            {item.published_file_id}
                          </StatusBadge>
                          <StatusBadge tone="neutral">{formatBytes(item.file_size)}</StatusBadge>
                          {item.already_mounted && <StatusBadge tone="ok">已挂载</StatusBadge>}
                        </div>
                        <div className="mt-1 text-[12px]" style={{ color: "var(--text-secondary)" }}>
                          作者：{item.author}
                          {item.tags.length > 0 && ` · 标签：${item.tags.join(", ")}`}
                        </div>
                        {item.required_ids.length > 0 && (
                          <div className="mt-1 text-[11.5px]" style={{ color: "var(--accent-amber)" }}>
                            依赖项：{item.required_ids.join(", ")}
                          </div>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            </section>
          )}

          {/* Download Queue */}
          <section className="surface-card rounded-xl p-5">
            <div className="mb-3 flex items-center justify-between">
              <h3 className="text-[14px] font-semibold">下载队列</h3>
              <button
                type="button"
                onClick={() => void handleRefreshDownloads()}
                className="btn-ghost inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-[11.5px]"
              >
                <RefreshCw className="h-3 w-3" />
                刷新
              </button>
            </div>
            {downloads.length === 0 ? (
              <div className="py-6 text-center text-[12.5px]" style={{ color: "var(--text-muted)" }}>
                当前没有下载任务
              </div>
            ) : (
              <div className="space-y-2.5">
                {downloads.map((task) => (
                  <div key={task.id} className="surface-inset rounded-lg p-3">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="truncate font-medium">{task.title}</span>
                        <StatusBadge tone="neutral" mono>
                          {task.published_file_id}
                        </StatusBadge>
                        <StatusBadge
                          tone={
                            task.status === "Completed"
                              ? "ok"
                              : task.status === "Failed"
                                ? "err"
                                : task.status === "Cancelled"
                                  ? "neutral"
                                  : "accent"
                          }
                        >
                          {task.status}
                        </StatusBadge>
                      </div>
                      {(task.status === "Queued" ||
                        task.status === "Downloading" ||
                        task.status === "FetchingMetadata") && (
                        <button
                          type="button"
                          onClick={() => void handleCancel(task.id)}
                          className="btn-ghost inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11.5px]"
                        >
                          <Trash2 className="h-3 w-3" />
                          取消
                        </button>
                      )}
                    </div>
                    <div
                      className="mt-2 h-1.5 w-full overflow-hidden rounded-full"
                      style={{ backgroundColor: "var(--bg-surface-hover)" }}
                    >
                      <div
                        className="h-full rounded-full transition-all"
                        style={{
                          width: `${Math.min(100, Math.max(0, task.progress))}%`,
                          backgroundColor:
                            task.status === "Failed"
                              ? "var(--status-err)"
                              : task.status === "Completed"
                                ? "var(--status-ok)"
                                : "var(--accent-primary)",
                        }}
                      />
                    </div>
                    <div className="mt-1.5 flex justify-between text-[11px] tabular-nums" style={{ color: "var(--text-muted)" }}>
                      <span>
                        {formatBytes(task.downloaded_bytes)} / {formatBytes(task.total_bytes)}
                      </span>
                      <span>{task.progress.toFixed(0)}%</span>
                    </div>
                    {task.error && (
                      <div className="mt-1 text-[11.5px]" style={{ color: "var(--status-err)" }}>
                        {task.error}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )}
          </section>
        </div>
      )}
    </div>
  );
}
