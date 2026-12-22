import { useCallback, useEffect, useRef, useState } from "react";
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
  Compass,
  Link2,
  Star,
  ExternalLink,
  ChevronLeft,
  ChevronRight,
  Package,
  X,
  Eye,
  RotateCcw,
  FolderOpen,
  Copy,
  Ban,
  AlertTriangle,
} from "lucide-react";
import { api, isTauri } from "../api/client";
import type {
  DownloadTask,
  SteamStatusResponse,
  WorkshopBrowseItem,
  WorkshopBrowseResult,
  WorkshopBrowseSort,
  WorkshopCollection,
  WorkshopItem,
} from "../types/models";
import { formatBytes } from "../utils/format";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";
import { EmptyState } from "../components/EmptyState";
import { WorkshopDetailDrawer } from "../components/WorkshopDetailDrawer";
import { ContextMenu, type ContextMenuItem } from "../components/ContextMenu";

interface WorkshopPageProps {
  steamStatus: SteamStatusResponse;
  steamInstallPath: string | null;
  onGoToSteam: () => void;
  onGoToSettings?: () => void;
  onAddonsChanged: () => void;
  onNotify: (tone: "ok" | "err" | "info", message: string) => void;
  focusWorkshopId?: string | null;
  focusWorkshopSeq?: number;
}

type WorkshopTab = "browse" | "parse" | "queue" | "local";

const SORT_OPTIONS: Array<{ id: WorkshopBrowseSort; label: string }> = [
  { id: "trend", label: "热门趋势" },
  { id: "mostpopular", label: "最受欢迎" },
  { id: "mostrecent", label: "最新发布" },
  { id: "mostsubscribed", label: "订阅最多" },
  { id: "toprated", label: "评分最高" },
];

const GMOD_TAGS: Array<{ id: string | null; label: string }> = [
  { id: null, label: "全部" },
  { id: "Gamemode", label: "游戏模式" },
  { id: "Map", label: "地图" },
  { id: "Weapon", label: "武器" },
  { id: "Vehicle", label: "载具" },
  { id: "NPC", label: "NPC" },
  { id: "Entity", label: "实体" },
  { id: "Tool", label: "工具" },
  { id: "Effects", label: "特效" },
  { id: "Model", label: "模型" },
  { id: "ServerContent", label: "服务器内容" },
];

function StarRatingRow({ stars }: { stars: number | null }) {
  const filled = stars !== null && stars > 0 ? Math.min(5, Math.max(0, Math.round(stars))) : 0;
  return (
    <div
      className="flex items-center gap-0.5"
      title={filled > 0 ? `评分 ${filled}/5` : "暂无评分"}
      aria-label={filled > 0 ? `评分 ${filled}/5` : "暂无评分"}
    >
      {[1, 2, 3, 4, 5].map((n) => (
        <Star
          key={n}
          className="h-3 w-3"
          style={{
            color: n <= filled ? "var(--accent-amber)" : "var(--border-strong)",
            fill: n <= filled ? "var(--accent-amber)" : "transparent",
          }}
          strokeWidth={1.8}
        />
      ))}
    </div>
  );
}

function WorkshopCardThumb({ item }: { item: WorkshopBrowseItem }) {
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    setFailed(false);
  }, [item.preview_url]);

  if (!item.preview_url || failed) {
    return (
      <div
        className="flex aspect-square w-full items-center justify-center"
        style={{ backgroundColor: "var(--bg-surface-2)", color: "var(--text-muted)" }}
      >
        <Package className="h-9 w-9 opacity-35" />
      </div>
    );
  }

  return (
    <div className="aspect-square w-full overflow-hidden" style={{ backgroundColor: "var(--bg-surface-2)" }}>
      <img
        src={item.preview_url}
        alt={item.title}
        loading="lazy"
        referrerPolicy="no-referrer"
        onError={() => setFailed(true)}
        className="h-full w-full object-cover transition-transform duration-200 group-hover:scale-[1.04]"
      />
    </div>
  );
}

export function WorkshopPage({
  steamStatus,
  steamInstallPath,
  onGoToSteam,
  onGoToSettings,
  onAddonsChanged,
  onNotify,
  focusWorkshopId = null,
  focusWorkshopSeq = 0,
}: WorkshopPageProps) {
  const [tab, setTab] = useState<WorkshopTab>("browse");

  // Browse state
  const [searchInput, setSearchInput] = useState("");
  const [appliedSearch, setAppliedSearch] = useState("");
  const [sort, setSort] = useState<WorkshopBrowseSort>("trend");
  const [tag, setTag] = useState<string | null>(null);
  const [page, setPage] = useState(1);
  const [browseResult, setBrowseResult] = useState<WorkshopBrowseResult | null>(null);
  const [browseLoading, setBrowseLoading] = useState(false);
  const [browseError, setBrowseError] = useState<string | null>(null);
  const browseRequestIdRef = useRef(0);

  // Detail drawer state
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [drawerLoading, setDrawerLoading] = useState(false);
  const [drawerError, setDrawerError] = useState<string | null>(null);
  const [drawerPreview, setDrawerPreview] = useState<WorkshopBrowseItem | null>(null);
  const [drawerDetail, setDrawerDetail] = useState<WorkshopItem | null>(null);
  const detailRequestRef = useRef(0);

  // Parse / Collection state
  const [input, setInput] = useState("");
  const [items, setItems] = useState<WorkshopItem[]>([]);
  const [collection, setCollection] = useState<WorkshopCollection | null>(null);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());

  // Downloads state
  const [downloads, setDownloads] = useState<DownloadTask[]>([]);

  // Local junction state
  const [junctionId, setJunctionId] = useState("");
  const [junctionSource, setJunctionSource] = useState("");
  const [busy, setBusy] = useState(false);

  // Context menu & delete-files confirm dialog state
  const [contextMenu, setContextMenu] = useState<{
    open: boolean;
    x: number;
    y: number;
    items: ContextMenuItem[];
  }>({ open: false, x: 0, y: 0, items: [] });
  const [confirmDeleteTask, setConfirmDeleteTask] = useState<DownloadTask | null>(null);

  const loggedIn = steamStatus.logged_in;

  const refreshDownloads = useCallback(async () => {
    if (!loggedIn) return;
    try {
      setDownloads(await api.steamListDownloads());
    } catch (err) {
      onNotify("err", String(err));
    }
  }, [loggedIn, onNotify]);

  useEffect(() => {
    if (!loggedIn) return;
    void refreshDownloads();
  }, [loggedIn, refreshDownloads]);

  const hasActiveDownloads = downloads.some(
    (t) =>
      t.status === "Queued" ||
      t.status === "Downloading" ||
      t.status === "FetchingMetadata" ||
      t.status === "Extracting"
  );

  useEffect(() => {
    if (!loggedIn || !hasActiveDownloads) return;
    const timer = window.setInterval(() => {
      void api
        .steamListDownloads()
        .then(setDownloads)
        .catch(() => {
          // Keep polling quietly; explicit user actions surface errors.
        });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [loggedIn, hasActiveDownloads]);

  const loadBrowse = useCallback(
    async (nextSearch: string, nextSort: WorkshopBrowseSort, nextTag: string | null, nextPage: number) => {
      const reqId = ++browseRequestIdRef.current;
      setBrowseLoading(true);
      setBrowseError(null);
      try {
        const res = await api.steamBrowseWorkshop({
          search_text: nextSearch.trim() || null,
          sort: nextSort,
          tag: nextTag,
          page: Math.max(1, nextPage),
          days: nextSort === "trend" || nextSort === "mostpopular" ? 7 : null,
        });
        if (reqId !== browseRequestIdRef.current) return;
        setBrowseResult(res);
      } catch (err) {
        if (reqId !== browseRequestIdRef.current) return;
        setBrowseError(String(err));
      } finally {
        if (reqId === browseRequestIdRef.current) {
          setBrowseLoading(false);
        }
      }
    },
    []
  );

  useEffect(() => {
    if (tab === "browse") {
      void loadBrowse(appliedSearch, sort, tag, page);
    }
  }, [tab, appliedSearch, sort, tag, page, loadBrowse]);

  useEffect(() => {
    if (!junctionSource && steamInstallPath && /^\d+$/.test(junctionId.trim())) {
      setJunctionSource(
        `${steamInstallPath.replace(/[\\/]+$/, "")}\\steamapps\\workshop\\content\\4000\\${junctionId.trim()}`
      );
    }
  }, [junctionId, steamInstallPath, junctionSource]);

  const handleOpenExternal = (url: string) => {
    if (isTauri()) {
      void api.openPath(url).catch((err) => onNotify("err", String(err)));
    } else {
      window.open(url, "_blank", "noopener,noreferrer");
    }
  };

  const handleBrowseSearchSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = searchInput.trim();
    if (trimmed === appliedSearch && page === 1) {
      void loadBrowse(trimmed, sort, tag, 1);
    } else {
      setPage(1);
      setAppliedSearch(trimmed);
    }
  };

  const handleClearSearch = () => {
    setSearchInput("");
    setPage(1);
    setAppliedSearch("");
  };

  const handleChangeSort = (next: WorkshopBrowseSort) => {
    setPage(1);
    setSort(next);
  };

  const handleChangeTag = (next: string | null) => {
    setPage(1);
    setTag(next);
  };

  const handleInspectBrowseItem = async (item: WorkshopBrowseItem) => {
    const requestId = ++detailRequestRef.current;
    setDrawerPreview(item);
    setDrawerDetail(null);
    setDrawerError(null);
    setDrawerOpen(true);
    setDrawerLoading(true);
    try {
      const detail = await api.steamGetWorkshopInfo(String(item.id));
      if (requestId !== detailRequestRef.current) return;
      setDrawerDetail(detail);
    } catch (err) {
      if (requestId !== detailRequestRef.current) return;
      setDrawerError(String(err));
    } finally {
      if (requestId === detailRequestRef.current) setDrawerLoading(false);
    }
  };

  useEffect(() => {
    if (!focusWorkshopId || !/^\d+$/.test(focusWorkshopId)) return;
    setTab("browse");
    const requestId = ++detailRequestRef.current;
    setDrawerPreview(null);
    setDrawerDetail(null);
    setDrawerError(null);
    setDrawerOpen(true);
    setDrawerLoading(true);
    void api
      .steamGetWorkshopInfo(focusWorkshopId)
      .then((detail) => {
        if (requestId !== detailRequestRef.current) return;
        setDrawerDetail(detail);
      })
      .catch((err) => {
        if (requestId !== detailRequestRef.current) return;
        setDrawerError(String(err));
      })
      .finally(() => {
        if (requestId === detailRequestRef.current) setDrawerLoading(false);
      });
  }, [focusWorkshopId, focusWorkshopSeq]);

  const handleEnqueueIds = async (ids: string[]) => {
    if (ids.length === 0) return;
    if (!loggedIn) {
      onNotify("info", "加入下载队列前请先登录 Steam 账号");
      onGoToSteam();
      return;
    }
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

  const isTaskActive = (status: DownloadTask["status"]) =>
    status === "Queued" ||
    status === "FetchingMetadata" ||
    status === "Downloading" ||
    status === "Extracting";

  const handleCopyId = async (id: string) => {
    try {
      await navigator.clipboard.writeText(id);
      onNotify("ok", `已复制工坊 ID：${id}`);
    } catch {
      onNotify("err", "复制失败，请手动复制");
    }
  };

  const handleInspectById = (id: string, preview: WorkshopBrowseItem | null = null) => {
    if (!/^\d+$/.test(id)) return;
    const requestId = ++detailRequestRef.current;
    setDrawerPreview(preview);
    setDrawerDetail(null);
    setDrawerError(null);
    setDrawerOpen(true);
    setDrawerLoading(true);
    void api
      .steamGetWorkshopInfo(id)
      .then((detail) => {
        if (requestId !== detailRequestRef.current) return;
        setDrawerDetail(detail);
      })
      .catch((err) => {
        if (requestId !== detailRequestRef.current) return;
        setDrawerError(String(err));
      })
      .finally(() => {
        if (requestId === detailRequestRef.current) setDrawerLoading(false);
      });
  };

  const handleCancel = async (taskId: string) => {
    try {
      setDownloads(await api.steamCancelDownload(taskId));
      onNotify("info", "已取消下载任务");
    } catch (err) {
      onNotify("err", String(err));
    }
  };

  const handleRetry = async (taskId: string) => {
    if (!loggedIn) {
      onNotify("info", "重试下载前请先登录 Steam 账号");
      onGoToSteam();
      return;
    }
    try {
      setDownloads(await api.steamRetryDownload(taskId));
      onNotify("ok", "已重新加入下载队列");
    } catch (err) {
      onNotify("err", String(err));
    }
  };

  const handleRemove = async (taskId: string, deleteFiles = false) => {
    try {
      setDownloads(await api.steamRemoveDownload(taskId, deleteFiles));
      if (deleteFiles) {
        onAddonsChanged();
        onNotify("info", "已删除下载记录并清理对应文件");
      } else {
        onNotify("info", "已从下载队列移除记录");
      }
    } catch (err) {
      onNotify("err", String(err));
    }
  };

  const handleClearFinished = async () => {
    try {
      setDownloads(await api.steamClearFinishedDownloads());
      onNotify("info", "已清空已完成、已失败和已取消的记录");
    } catch (err) {
      onNotify("err", String(err));
    }
  };

  const openTaskFolder = (task: DownloadTask) => {
    if (!task.target_path) {
      onNotify("info", "该任务暂无本地目标路径");
      return;
    }
    void api.openPath(task.target_path).catch((err) => onNotify("err", String(err)));
  };

  const openBrowseContextMenu = (e: React.MouseEvent, item: WorkshopBrowseItem) => {
    e.preventDefault();
    const idStr = String(item.id);
    const items: ContextMenuItem[] = [
      {
        id: "detail",
        label: "查看详情",
        icon: Eye,
        onSelect: () => void handleInspectBrowseItem(item),
      },
      {
        id: "download",
        label: loggedIn ? "加入下载" : "登录后下载",
        icon: loggedIn ? Download : Lock,
        onSelect: () => void handleEnqueueIds([idStr]),
      },
      {
        id: "copy-id",
        label: "复制 ID",
        icon: Copy,
        dividerBefore: true,
        onSelect: () => void handleCopyId(idStr),
      },
      {
        id: "open-web",
        label: "打开 Steam 网页",
        icon: ExternalLink,
        onSelect: () => handleOpenExternal(item.file_url),
      },
    ];
    setContextMenu({ open: true, x: e.clientX, y: e.clientY, items });
  };

  const openQueueContextMenu = (e: React.MouseEvent, task: DownloadTask) => {
    e.preventDefault();
    const steamUrl = `https://steamcommunity.com/sharedfiles/filedetails/?id=${task.published_file_id}`;
    const menuItems: ContextMenuItem[] = [];

    if (isTaskActive(task.status)) {
      menuItems.push({
        id: "cancel",
        label: "取消下载",
        icon: Ban,
        danger: true,
        onSelect: () => void handleCancel(task.id),
      });
      menuItems.push({
        id: "detail",
        label: "查看详情",
        icon: Eye,
        onSelect: () => handleInspectById(task.published_file_id),
      });
    } else if (task.status === "Completed") {
      menuItems.push({
        id: "open-dir",
        label: "打开所在目录",
        icon: FolderOpen,
        disabled: !task.target_path,
        onSelect: () => openTaskFolder(task),
      });
      menuItems.push({
        id: "detail",
        label: "查看详情",
        icon: Eye,
        onSelect: () => handleInspectById(task.published_file_id),
      });
      menuItems.push({
        id: "remove",
        label: "删除记录",
        icon: Trash2,
        dividerBefore: true,
        onSelect: () => void handleRemove(task.id, false),
      });
      menuItems.push({
        id: "remove-files",
        label: "删除记录并清理文件",
        icon: AlertTriangle,
        danger: true,
        disabled: !task.target_path,
        onSelect: () => setConfirmDeleteTask(task),
      });
    } else {
      menuItems.push({
        id: "retry",
        label: "重试下载",
        icon: RotateCcw,
        onSelect: () => void handleRetry(task.id),
      });
      menuItems.push({
        id: "detail",
        label: "查看详情",
        icon: Eye,
        onSelect: () => handleInspectById(task.published_file_id),
      });
      menuItems.push({
        id: "remove",
        label: "删除记录",
        icon: Trash2,
        danger: true,
        dividerBefore: true,
        onSelect: () => void handleRemove(task.id, false),
      });
    }

    menuItems.push({
      id: "copy-id",
      label: "复制 ID",
      icon: Copy,
      dividerBefore: true,
      onSelect: () => void handleCopyId(task.published_file_id),
    });
    menuItems.push({
      id: "open-web",
      label: "打开 Steam 网页",
      icon: ExternalLink,
      onSelect: () => handleOpenExternal(steamUrl),
    });

    setContextMenu({ open: true, x: e.clientX, y: e.clientY, items: menuItems });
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

  const totalPages = browseResult?.total_pages ?? null;
  const hasNextPage =
    totalPages !== null ? page < totalPages : (browseResult?.items.length ?? 0) >= 24;

  const tabs: Array<{ id: WorkshopTab; label: string; icon: typeof Compass; count?: number }> = [
    { id: "browse", label: "浏览工坊", icon: Compass },
    { id: "parse", label: "ID / 合集解析", icon: Link2 },
    { id: "queue", label: "下载队列", icon: Download, count: downloads.length },
    { id: "local", label: "本机 Steam 复用", icon: FolderSymlink },
  ];

  return (
    <div className="space-y-5">
      <PageHeader
        title="创意工坊"
        subtitle="以原生界面浏览、筛选并解析 Garry's Mod 创意工坊项目，或复用本机 Steam 工坊目录。"
      />

      {/* Tabs */}
      <div
        className="inline-flex flex-wrap rounded-lg border p-0.5"
        style={{
          backgroundColor: "var(--bg-surface-2)",
          borderColor: "var(--border-subtle)",
        }}
      >
        {tabs.map((t) => {
          const Icon = t.icon;
          const active = tab === t.id;
          return (
            <button
              key={t.id}
              type="button"
              onClick={() => setTab(t.id)}
              className="inline-flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-[12.5px] font-medium transition-colors"
              style={{
                backgroundColor: active ? "var(--bg-surface)" : "transparent",
                color: active ? "var(--text-primary)" : "var(--text-muted)",
              }}
            >
              <Icon className="h-3.5 w-3.5" />
              {t.label}
              {t.count !== undefined && t.count > 0 && (
                <span
                  className="rounded px-1.5 text-[10.5px] tabular-nums"
                  style={{ backgroundColor: "var(--accent-primary-soft)", color: "var(--accent-primary)" }}
                >
                  {t.count}
                </span>
              )}
            </button>
          );
        })}
      </div>

      {!loggedIn && (tab === "browse" || tab === "parse") && (
        <div
          className="surface-card flex flex-wrap items-center justify-between gap-3 rounded-xl px-4 py-3 text-[12.5px]"
          style={{ borderColor: "rgba(240, 151, 59, 0.35)" }}
        >
          <div className="flex items-center gap-2.5" style={{ color: "var(--text-secondary)" }}>
            <Lock className="h-4 w-4 shrink-0" style={{ color: "var(--accent-amber)" }} />
            <span>当前未登录：可自由浏览与查看工坊内容，加入下载队列前需先登录 Steam 账号。</span>
          </div>
          <button
            type="button"
            onClick={onGoToSteam}
            className="btn-amber rounded-lg px-3.5 py-1.5 text-[12px] font-semibold"
          >
            前往 Steam 登录
          </button>
        </div>
      )}

      {tab === "local" ? (
        <section className="surface-card space-y-4 rounded-xl p-5">
          <div>
            <h2 className="text-[14px] font-semibold">创建 NTFS Junction 复用本机已订阅工坊</h2>
            <p className="mt-1 text-[12.5px]" style={{ color: "var(--text-secondary)" }}>
              将本机 Steam 客户端下载的工坊目录链接到{" "}
              <code className="font-mono">content/workshop/4000/&lt;id&gt;</code>，避免重复占用磁盘空间。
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
      ) : tab === "queue" && !loggedIn ? (
        <EmptyState
          icon={Lock}
          tone="warn"
          title="未登录：下载队列已锁定"
          description="您可以继续在「浏览工坊」和「ID / 合集解析」中自由查看内容。加入下载队列与管理下载任务前，请先登录 Steam 账号。"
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
      ) : tab === "browse" ? (
        <div className="flex flex-col gap-5 lg:flex-row lg:items-start">
          {/* Left Filter Sidebar (Steam GMod Workshop layout) */}
          <aside className="surface-card w-full shrink-0 space-y-5 rounded-xl p-4 lg:w-56">
            {/* Search */}
            <form onSubmit={handleBrowseSearchSubmit} className="space-y-2">
              <div className="text-[11.5px] font-semibold tracking-wide uppercase" style={{ color: "var(--text-muted)" }}>
                搜索工坊
              </div>
              <div className="relative">
                <Search
                  className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2"
                  style={{ color: "var(--text-muted)" }}
                />
                <input
                  type="text"
                  value={searchInput}
                  onChange={(e) => setSearchInput(e.target.value)}
                  placeholder="输入关键词..."
                  className="ui-input w-full py-1.5 pr-7 pl-8 text-[12.5px]"
                />
                {searchInput && (
                  <button
                    type="button"
                    onClick={handleClearSearch}
                    className="absolute top-1/2 right-2 -translate-y-1/2 rounded p-0.5 opacity-60 hover:opacity-100"
                    aria-label="清空搜索"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                )}
              </div>
              <button
                type="submit"
                disabled={browseLoading}
                className="btn-primary w-full rounded-lg py-1.5 text-[12px] font-semibold"
              >
                搜索
              </button>
            </form>

            {/* Sort */}
            <div className="space-y-1.5 border-t pt-4" style={{ borderColor: "var(--border-subtle)" }}>
              <div className="mb-1 text-[11.5px] font-semibold tracking-wide uppercase" style={{ color: "var(--text-muted)" }}>
                排序方式
              </div>
              <div className="space-y-0.5">
                {SORT_OPTIONS.map((opt) => {
                  const active = sort === opt.id;
                  return (
                    <button
                      key={opt.id}
                      type="button"
                      onClick={() => handleChangeSort(opt.id)}
                      className="flex w-full items-center justify-between rounded-md px-2.5 py-1.5 text-left text-[12.5px] font-medium transition-colors"
                      style={{
                        backgroundColor: active ? "var(--accent-primary-soft)" : "transparent",
                        color: active ? "var(--accent-primary)" : "var(--text-secondary)",
                      }}
                    >
                      <span>{opt.label}</span>
                      {active && (
                        <span
                          className="h-1.5 w-1.5 rounded-full"
                          style={{ backgroundColor: "var(--accent-primary)" }}
                        />
                      )}
                    </button>
                  );
                })}
              </div>
            </div>

            {/* Categories */}
            <div className="space-y-1.5 border-t pt-4" style={{ borderColor: "var(--border-subtle)" }}>
              <div className="mb-1 text-[11.5px] font-semibold tracking-wide uppercase" style={{ color: "var(--text-muted)" }}>
                按分类浏览
              </div>
              <div className="grid grid-cols-2 gap-1 lg:grid-cols-1">
                {GMOD_TAGS.map((t) => {
                  const active = tag === t.id;
                  return (
                    <button
                      key={t.label}
                      type="button"
                      onClick={() => handleChangeTag(t.id)}
                      className="flex items-center justify-between rounded-md px-2.5 py-1.5 text-left text-[12.5px] transition-colors"
                      style={{
                        backgroundColor: active ? "var(--accent-primary-soft)" : "transparent",
                        color: active ? "var(--accent-primary)" : "var(--text-secondary)",
                        fontWeight: active ? 600 : 400,
                      }}
                    >
                      <span>{t.label}</span>
                      {t.id && (
                        <span className="font-mono text-[10px] opacity-55">
                          {t.id}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>
          </aside>

          {/* Right Main Grid Area */}
          <div className="min-w-0 flex-1 space-y-3.5">
            {/* Compact Status Bar */}
            <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
              <div className="flex flex-wrap items-center gap-2 text-[12.5px]">
                <span className="font-semibold">
                  {GMOD_TAGS.find((t) => t.id === tag)?.label ?? "全部"}
                </span>
                <span style={{ color: "var(--text-muted)" }}>·</span>
                <span style={{ color: "var(--text-secondary)" }}>
                  {SORT_OPTIONS.find((s) => s.id === sort)?.label}
                </span>
                {appliedSearch && (
                  <>
                    <span style={{ color: "var(--text-muted)" }}>·</span>
                    <StatusBadge tone="accent">关键词: {appliedSearch}</StatusBadge>
                  </>
                )}
                {browseResult?.total_items !== null && browseResult?.total_items !== undefined && (
                  <span className="text-[12px] tabular-nums" style={{ color: "var(--text-muted)" }}>
                    共 {browseResult.total_items.toLocaleString("zh-CN")} 项
                  </span>
                )}
              </div>
              <div className="flex items-center gap-2">
                {browseLoading && (
                  <span
                    className="inline-flex items-center gap-1.5 text-[11.5px] font-medium"
                    style={{ color: "var(--accent-primary)" }}
                  >
                    <RefreshCw className="h-3.5 w-3.5 animate-spin" />
                    加载中...
                  </span>
                )}
                <button
                  type="button"
                  disabled={browseLoading}
                  onClick={() => void loadBrowse(appliedSearch, sort, tag, page)}
                  className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-[12px]"
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${browseLoading ? "animate-spin" : ""}`} />
                  刷新
                </button>
              </div>
            </div>

            {/* Error banner */}
            {browseError && (
              <div
                className="flex flex-wrap items-center justify-between gap-3 rounded-xl border px-4 py-3 text-[12.5px]"
                style={{
                  backgroundColor: "var(--status-err-soft)",
                  borderColor: "rgba(251, 113, 133, 0.35)",
                  color: "var(--status-err)",
                }}
              >
                <span>拉取创意工坊列表失败：{browseError}</span>
                <div className="flex items-center gap-2">
                  {onGoToSettings && (
                    <button
                      type="button"
                      onClick={onGoToSettings}
                      className="btn-amber rounded-lg px-3 py-1 text-[12px] font-semibold"
                    >
                      设置 -&gt; 网络与代理
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => void loadBrowse(appliedSearch, sort, tag, page)}
                    className="btn-ghost rounded-lg px-3 py-1 text-[12px]"
                  >
                    重试
                  </button>
                </div>
              </div>
            )}

            {/* Card Grid */}
            {browseLoading && !browseResult ? (
              <div className="grid grid-cols-2 gap-3.5 sm:grid-cols-3 xl:grid-cols-4 2xl:grid-cols-5">
                {Array.from({ length: 10 }).map((_, idx) => (
                  <div
                    key={idx}
                    className="surface-card animate-pulse overflow-hidden rounded-lg"
                  >
                    <div className="aspect-square w-full" style={{ backgroundColor: "var(--bg-surface-2)" }} />
                    <div className="space-y-2 p-2.5">
                      <div className="h-3 w-16 rounded" style={{ backgroundColor: "var(--bg-surface-2)" }} />
                      <div className="h-3.5 w-4/5 rounded" style={{ backgroundColor: "var(--bg-surface-2)" }} />
                      <div className="h-3 w-1/2 rounded" style={{ backgroundColor: "var(--bg-surface-2)" }} />
                    </div>
                  </div>
                ))}
              </div>
            ) : browseResult && browseResult.items.length === 0 && !browseLoading ? (
              <EmptyState
                icon={Compass}
                title="没有找到匹配的工坊项目"
                description="尝试切换分类标签、排序方式或清空搜索关键词后重新查询。"
              />
            ) : (
              <>
                <div className="relative">
                  {browseLoading && (
                    <div
                      className="absolute inset-0 z-10 flex items-start justify-center rounded-xl pt-16 backdrop-blur-[1px]"
                      style={{ backgroundColor: "color-mix(in srgb, var(--bg-app) 62%, transparent)" }}
                    >
                      <div className="surface-card inline-flex items-center gap-2 rounded-full px-4 py-2 text-[12.5px] font-medium shadow-md">
                        <RefreshCw className="h-4 w-4 animate-spin" style={{ color: "var(--accent-primary)" }} />
                        正在加载创意工坊内容...
                      </div>
                    </div>
                  )}
                  <div
                    className={`grid grid-cols-2 gap-3.5 transition-opacity sm:grid-cols-3 xl:grid-cols-4 2xl:grid-cols-5 ${
                      browseLoading ? "opacity-50" : "opacity-100"
                    }`}
                  >
                    {(browseResult?.items ?? []).map((item) => {
                      const idStr = String(item.id);
                      return (
                        <article
                          key={idStr}
                          onContextMenu={(e) => openBrowseContextMenu(e, item)}
                          className="surface-card group flex flex-col overflow-hidden rounded-lg transition-colors hover:border-[var(--accent-primary)]"
                        >
                          {/* Edge-to-edge square cover with clean hover action bar */}
                          <div className="relative">
                            <button
                              type="button"
                              onClick={() => void handleInspectBrowseItem(item)}
                              className="block w-full text-left"
                            >
                              <WorkshopCardThumb item={item} />
                            </button>
                            <div className="pointer-events-none absolute inset-x-0 bottom-0 flex items-center gap-1 bg-gradient-to-t from-black/80 via-black/45 to-transparent p-2 pt-7 opacity-0 transition-opacity duration-150 group-hover:pointer-events-auto group-hover:opacity-100 focus-within:pointer-events-auto focus-within:opacity-100">
                              <button
                                type="button"
                                onClick={() => void handleInspectBrowseItem(item)}
                                className="inline-flex flex-1 items-center justify-center gap-1 rounded bg-white/15 px-2 py-1 text-[11px] font-medium text-white backdrop-blur-xs transition-colors hover:bg-white/25"
                              >
                                <Eye className="h-3 w-3" />
                                详情
                              </button>
                              <button
                                type="button"
                                disabled={busy}
                                onClick={() => void handleEnqueueIds([idStr])}
                                className="inline-flex flex-1 items-center justify-center gap-1 rounded bg-[var(--accent-primary)] px-2 py-1 text-[11px] font-semibold text-white transition-opacity hover:opacity-95 disabled:opacity-50"
                                title={loggedIn ? "加入下载队列" : "请先登录 Steam 账号后再下载"}
                              >
                                {loggedIn ? (
                                  <>
                                    <Download className="h-3 w-3" />
                                    下载
                                  </>
                                ) : (
                                  <>
                                    <Lock className="h-3 w-3" />
                                    登录
                                  </>
                                )}
                              </button>
                              <button
                                type="button"
                                onClick={() => handleOpenExternal(item.file_url)}
                                className="inline-flex shrink-0 items-center justify-center rounded bg-white/15 p-1 text-white backdrop-blur-xs transition-colors hover:bg-white/25"
                                title="在浏览器中打开原页"
                              >
                                <ExternalLink className="h-3 w-3" />
                              </button>
                            </div>
                          </div>

                          {/* Steam-clean meta block */}
                          <div className="flex flex-1 flex-col gap-1 p-2.5">
                            <StarRatingRow stars={item.rating_stars} />
                            <button
                              type="button"
                              onClick={() => void handleInspectBrowseItem(item)}
                              className="line-clamp-2 text-left text-[12.5px] leading-snug font-semibold transition-colors hover:text-[var(--accent-primary)]"
                              title={item.title}
                            >
                              {item.title}
                            </button>
                            <div
                              className="mt-auto truncate pt-0.5 text-[11px]"
                              style={{ color: "var(--text-muted)" }}
                              title={`创作者: ${item.author || "未知"} · ID ${idStr}`}
                            >
                              创作者: {item.author || "未知"}
                            </div>
                          </div>
                        </article>
                      );
                    })}
                  </div>
                </div>

                {/* Pagination */}
                {browseResult && (
                  <div className="surface-card flex flex-wrap items-center justify-between gap-3 rounded-xl px-4 py-2.5 text-[12.5px]">
                    <div style={{ color: "var(--text-secondary)" }}>
                      第 <span className="font-mono font-semibold">{page}</span>
                      {totalPages !== null ? ` / ${totalPages}` : ""} 页
                      {browseResult.total_items !== null && (
                        <span className="ml-2" style={{ color: "var(--text-muted)" }}>
                          （共 {browseResult.total_items.toLocaleString("zh-CN")} 项）
                        </span>
                      )}
                    </div>
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        disabled={page <= 1 || browseLoading}
                        onClick={() => setPage((p) => Math.max(1, p - 1))}
                        className="btn-ghost inline-flex items-center gap-1 rounded-lg px-3 py-1 text-[12px]"
                      >
                        <ChevronLeft className="h-3.5 w-3.5" />
                        上一页
                      </button>
                      <button
                        type="button"
                        disabled={!hasNextPage || browseLoading}
                        onClick={() => setPage((p) => p + 1)}
                        className="btn-ghost inline-flex items-center gap-1 rounded-lg px-3 py-1 text-[12px]"
                      >
                        下一页
                        <ChevronRight className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  </div>
                )}
              </>
            )}
          </div>
        </div>
      ) : tab === "parse" ? (
        <div className="space-y-5">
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
                公开元数据可免登录查询；加入下载队列需先登录 Steam 账号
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
                    onClick={() => void handleEnqueueIds(Array.from(selectedIds))}
                    disabled={busy || selectedIds.size === 0}
                    className={
                      loggedIn
                        ? "btn-primary inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-[12.5px] font-semibold"
                        : "btn-amber inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-[12.5px] font-semibold"
                    }
                  >
                    {loggedIn ? (
                      <>
                        <Download className="h-3.5 w-3.5" />
                        下载选中 ({selectedIds.size})
                      </>
                    ) : (
                      <>
                        <Lock className="h-3.5 w-3.5" />
                        登录后下载 ({selectedIds.size})
                      </>
                    )}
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
        </div>
      ) : (
        <section className="surface-card rounded-xl p-5">
          <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-[14px] font-semibold">下载队列</h3>
            <div className="flex items-center gap-2">
              <button
                type="button"
                disabled={!downloads.some((t) => !isTaskActive(t.status))}
                onClick={() => void handleClearFinished()}
                className="btn-ghost inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-[11.5px]"
              >
                <Trash2 className="h-3 w-3" />
                清空已完成
              </button>
              <button
                type="button"
                onClick={() => void refreshDownloads()}
                className="btn-ghost inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-[11.5px]"
              >
                <RefreshCw className="h-3 w-3" />
                刷新
              </button>
            </div>
          </div>
          {downloads.length === 0 ? (
            <div className="py-10 text-center text-[12.5px]" style={{ color: "var(--text-muted)" }}>
              当前没有下载任务。可在「浏览工坊」或「ID / 合集解析」中添加项目。
            </div>
          ) : (
            <div className="space-y-2.5">
              {downloads.map((task) => {
                const active = isTaskActive(task.status);
                return (
                  <div
                    key={task.id}
                    onContextMenu={(e) => openQueueContextMenu(e, task)}
                    className="surface-inset rounded-lg p-3 transition-colors hover:border-[var(--border-strong)]"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex min-w-0 items-center gap-2">
                        <button
                          type="button"
                          onClick={() => handleInspectById(task.published_file_id)}
                          className="truncate text-left font-medium hover:text-[var(--accent-primary)]"
                          title={task.title}
                        >
                          {task.title}
                        </button>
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
                      <div className="flex shrink-0 items-center gap-1.5">
                        {active && (
                          <button
                            type="button"
                            onClick={() => void handleCancel(task.id)}
                            className="btn-ghost inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11.5px]"
                            title="取消下载"
                          >
                            <Ban className="h-3 w-3" />
                            取消
                          </button>
                        )}
                        {task.status === "Completed" && task.target_path && (
                          <button
                            type="button"
                            onClick={() => openTaskFolder(task)}
                            className="btn-ghost rounded-md p-1.5"
                            title="打开所在目录"
                            aria-label="打开所在目录"
                          >
                            <FolderOpen className="h-3.5 w-3.5" />
                          </button>
                        )}
                        {(task.status === "Failed" || task.status === "Cancelled") && (
                          <button
                            type="button"
                            onClick={() => void handleRetry(task.id)}
                            className="btn-ghost inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11.5px]"
                            title="重试下载"
                          >
                            <RotateCcw className="h-3 w-3" />
                            重试
                          </button>
                        )}
                        {!active && (
                          <button
                            type="button"
                            onClick={() => void handleRemove(task.id, false)}
                            className="btn-ghost rounded-md p-1.5 hover:text-[var(--status-err)]"
                            title="删除记录"
                            aria-label="删除记录"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        )}
                      </div>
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
                );
              })}
            </div>
          )}
        </section>
      )}

      <WorkshopDetailDrawer
        open={drawerOpen}
        loading={drawerLoading}
        error={drawerError}
        previewItem={drawerPreview}
        detail={drawerDetail}
        loggedIn={loggedIn}
        onClose={() => setDrawerOpen(false)}
        onDownload={(id) => void handleEnqueueIds([id])}
        onGoToSteam={onGoToSteam}
        onOpenExternal={handleOpenExternal}
      />

      <ContextMenu
        open={contextMenu.open}
        x={contextMenu.x}
        y={contextMenu.y}
        items={contextMenu.items}
        onClose={() => setContextMenu((prev) => ({ ...prev, open: false }))}
      />

      {confirmDeleteTask && (
        <div
          className="fixed inset-0 z-[60] flex items-center justify-center bg-black/50 p-4"
          onClick={() => setConfirmDeleteTask(null)}
        >
          <div
            className="surface-card w-full max-w-md space-y-4 rounded-xl p-5 shadow-2xl"
            style={{ borderColor: "var(--border-strong)" }}
            onClick={(e) => e.stopPropagation()}
            role="dialog"
            aria-modal="true"
            aria-label="确认删除下载文件"
          >
            <div className="flex items-start gap-3">
              <div
                className="mt-0.5 flex h-9 w-9 shrink-0 items-center justify-center rounded-lg"
                style={{
                  backgroundColor: "var(--status-err-soft)",
                  color: "var(--status-err)",
                }}
              >
                <AlertTriangle className="h-4.5 w-4.5" />
              </div>
              <div className="min-w-0">
                <h3 className="text-[14px] font-semibold">删除记录并清理文件</h3>
                <p className="mt-1 text-[12.5px] leading-relaxed" style={{ color: "var(--text-secondary)" }}>
                  确定移除「{confirmDeleteTask.title}」（ID {confirmDeleteTask.published_file_id}）并删除已下载的本地文件吗？此操作无法撤销。
                </p>
                {confirmDeleteTask.target_path && (
                  <pre className="code-block mt-2 overflow-x-auto rounded-lg px-2.5 py-1.5 text-[11px] break-all whitespace-pre-wrap">
                    {confirmDeleteTask.target_path}
                  </pre>
                )}
              </div>
            </div>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setConfirmDeleteTask(null)}
                className="btn-ghost rounded-lg px-3.5 py-1.5 text-[12.5px] font-medium"
              >
                取消
              </button>
              <button
                type="button"
                onClick={() => {
                  const target = confirmDeleteTask;
                  setConfirmDeleteTask(null);
                  void handleRemove(target.id, true);
                }}
                className="btn-danger rounded-lg px-3.5 py-1.5 text-[12.5px] font-semibold"
              >
                确认删除
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
