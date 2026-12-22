import { useEffect, useState } from "react";
import {
  X,
  Download,
  ExternalLink,
  Package,
  Tag,
  Link2,
  Lock,
  Maximize2,
  Minimize2,
  ZoomIn,
} from "lucide-react";
import type { WorkshopBrowseItem, WorkshopItem } from "../types/models";
import { formatBytes, formatTimestamp } from "../utils/format";
import { StatusBadge } from "./StatusBadge";
import { SteamBbCode } from "./SteamBbCode";
import { ImageLightbox } from "./ImageLightbox";

interface WorkshopDetailDrawerProps {
  open: boolean;
  loading: boolean;
  error: string | null;
  previewItem: WorkshopBrowseItem | null;
  detail: WorkshopItem | null;
  loggedIn: boolean;
  onClose: () => void;
  onDownload: (id: string) => void;
  onGoToSteam: () => void;
  onOpenExternal: (url: string) => void;
}

export function WorkshopDetailDrawer({
  open,
  loading,
  error,
  previewItem,
  detail,
  loggedIn,
  onClose,
  onDownload,
  onGoToSteam,
  onOpenExternal,
}: WorkshopDetailDrawerProps) {
  const [maximized, setMaximized] = useState(false);
  const [lightboxSrc, setLightboxSrc] = useState<string | null>(null);

  useEffect(() => {
    if (!open) {
      setLightboxSrc(null);
    }
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (lightboxSrc) return;
      e.preventDefault();
      if (maximized) setMaximized(false);
      else onClose();
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, lightboxSrc, maximized, onClose]);

  if (!open) return null;

  const id = detail?.published_file_id ?? (previewItem ? String(previewItem.id) : "");
  const title = detail?.title ?? previewItem?.title ?? "工坊项目详情";
  const rawDetailAuthor = detail?.author?.trim() ?? "";
  const isRawSteamId = /^\d{15,20}$/.test(rawDetailAuthor);
  const previewAuthor = previewItem?.author?.trim() ?? "";
  const author =
    rawDetailAuthor && !isRawSteamId
      ? rawDetailAuthor
      : previewAuthor || rawDetailAuthor || "未知作者";
  const authorSteamId =
    detail?.author_steamid?.trim() || (isRawSteamId ? rawDetailAuthor : "");
  const previewUrl = detail?.preview_url ?? previewItem?.preview_url ?? null;
  const fileUrl =
    previewItem?.file_url ||
    (id ? `https://steamcommunity.com/sharedfiles/filedetails/?id=${id}` : "");

  return (
    <>
      <div className="fixed inset-0 z-40 flex justify-end bg-black/45">
        {!maximized && <div className="flex-1" onClick={onClose} />}
        <div
          className={`flex h-full flex-col shadow-2xl transition-all duration-150 ${
            maximized ? "inset-0 w-full max-w-none" : "w-full max-w-xl border-l"
          }`}
          style={{
            backgroundColor: "var(--bg-surface)",
            borderColor: "var(--border-subtle)",
          }}
        >
          <div
            className="flex items-center justify-between border-b px-5 py-4"
            style={{ borderColor: "var(--border-subtle)" }}
          >
            <div className="min-w-0 pr-3">
              <div className="truncate text-[14px] font-semibold">{title}</div>
              <div className="mt-0.5 font-mono text-[11px]" style={{ color: "var(--text-muted)" }}>
                ID {id || "--"}
              </div>
            </div>
            <div className="flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                onClick={() => setMaximized((m) => !m)}
                className="btn-ghost rounded-lg p-1.5"
                title={maximized ? "还原侧栏大小" : "最大化窗口"}
                aria-label={maximized ? "还原侧栏大小" : "最大化窗口"}
              >
                {maximized ? (
                  <Minimize2 className="h-4 w-4" />
                ) : (
                  <Maximize2 className="h-4 w-4" />
                )}
              </button>
              <button
                type="button"
                onClick={onClose}
                className="btn-ghost rounded-lg p-1.5"
                title="关闭详情 (Esc)"
                aria-label="关闭详情"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
          </div>

          <div className="flex-1 space-y-4 overflow-y-auto p-5">
            <div className={`space-y-4 ${maximized ? "mx-auto max-w-5xl" : ""}`}>
              {previewUrl ? (
                <button
                  type="button"
                  onClick={() => setLightboxSrc(previewUrl)}
                  className="group relative block w-full cursor-zoom-in overflow-hidden rounded-xl border text-left"
                  style={{ borderColor: "var(--border-subtle)" }}
                  title="点击放大查看封面图"
                >
                  <img
                    src={previewUrl}
                    alt={title}
                    referrerPolicy="no-referrer"
                    className={`w-full object-cover transition-transform duration-200 group-hover:scale-[1.02] ${
                      maximized ? "max-h-[420px] object-contain bg-black/20" : "aspect-video"
                    }`}
                  />
                  <span className="pointer-events-none absolute right-2.5 bottom-2.5 inline-flex items-center gap-1 rounded-md bg-black/65 px-2 py-1 text-[11px] font-medium text-white opacity-0 backdrop-blur-xs transition-opacity group-hover:opacity-100">
                    <ZoomIn className="h-3.5 w-3.5" />
                    放大查看
                  </span>
                </button>
              ) : (
                <div
                  className="surface-inset flex aspect-video w-full items-center justify-center rounded-xl"
                  style={{ color: "var(--text-muted)" }}
                >
                  <Package className="h-10 w-10 opacity-45" />
                </div>
              )}

              {loading && (
                <div className="py-6 text-center text-[12.5px]" style={{ color: "var(--text-muted)" }}>
                  正在获取工坊完整元数据...
                </div>
              )}

              {!loading && error && (
                <div
                  className="rounded-lg p-3.5 text-[12px]"
                  style={{
                    backgroundColor: "var(--status-err-soft)",
                    color: "var(--status-err)",
                  }}
                >
                  {error}
                </div>
              )}

              <div className={`surface-inset grid gap-3 rounded-lg p-3.5 text-[12px] ${maximized ? "grid-cols-4" : "grid-cols-2"}`}>
                <div>
                  <div style={{ color: "var(--text-muted)" }}>作者</div>
                  <div className="mt-0.5 truncate font-medium" title={authorSteamId ? `${author} (${authorSteamId})` : author}>
                    {author}
                  </div>
                  {authorSteamId && authorSteamId !== author && (
                    <div className="truncate font-mono text-[10.5px]" style={{ color: "var(--text-muted)" }}>
                      {authorSteamId}
                    </div>
                  )}
                </div>
                <div>
                  <div style={{ color: "var(--text-muted)" }}>文件大小</div>
                  <div className="mt-0.5 font-mono tabular-nums">
                    {detail ? formatBytes(detail.file_size) : "--"}
                  </div>
                </div>
                <div>
                  <div style={{ color: "var(--text-muted)" }}>更新时间</div>
                  <div className="mt-0.5 tabular-nums">
                    {detail ? formatTimestamp(detail.time_updated) : "--"}
                  </div>
                </div>
                <div>
                  <div style={{ color: "var(--text-muted)" }}>挂载状态</div>
                  <div className="mt-0.5">
                    {detail?.already_mounted ? (
                      <StatusBadge tone="ok">已挂载</StatusBadge>
                    ) : (
                      <StatusBadge tone="neutral">未挂载</StatusBadge>
                    )}
                  </div>
                </div>
              </div>

              {detail && detail.tags.length > 0 && (
                <div>
                  <div className="mb-1.5 flex items-center gap-1.5 text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                    <Tag className="h-3.5 w-3.5" />
                    标签
                  </div>
                  <div className="flex flex-wrap gap-1.5">
                    {detail.tags.map((tag) => (
                      <StatusBadge key={tag} tone="neutral">
                        {tag}
                      </StatusBadge>
                    ))}
                  </div>
                </div>
              )}

              {detail && detail.required_ids.length > 0 && (
                <div>
                  <div className="mb-1.5 flex items-center gap-1.5 text-[12px] font-medium" style={{ color: "var(--accent-amber)" }}>
                    <Link2 className="h-3.5 w-3.5" />
                    前置依赖 ({detail.required_ids.length})
                  </div>
                  <div className="flex flex-wrap gap-1.5">
                    {detail.required_ids.map((reqId) => (
                      <StatusBadge key={reqId} tone="amber" mono>
                        {reqId}
                      </StatusBadge>
                    ))}
                  </div>
                </div>
              )}

              {detail?.description && (
                <div>
                  <div className="mb-1.5 text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                    简介
                  </div>
                  <div
                    className={`surface-inset overflow-y-auto rounded-lg p-3.5 ${
                      maximized ? "max-h-none" : "max-h-80"
                    }`}
                    style={{ color: "var(--text-secondary)" }}
                  >
                    <SteamBbCode
                      text={detail.description}
                      onImageClick={(url) => setLightboxSrc(url)}
                    />
                  </div>
                </div>
              )}
            </div>
          </div>

          <div
            className="flex items-center gap-2.5 border-t px-5 py-3.5"
            style={{ borderColor: "var(--border-subtle)" }}
          >
            {loggedIn ? (
              <button
                type="button"
                disabled={!id}
                onClick={() => id && onDownload(id)}
                className="btn-primary inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg px-4 py-2 text-[12.5px] font-semibold"
              >
                <Download className="h-4 w-4" />
                加入下载队列
              </button>
            ) : (
              <button
                type="button"
                onClick={() => {
                  onClose();
                  onGoToSteam();
                }}
                className="btn-amber inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg px-4 py-2 text-[12.5px] font-semibold"
              >
                <Lock className="h-4 w-4" />
                登录后下载
              </button>
            )}
            <button
              type="button"
              disabled={!fileUrl}
              onClick={() => fileUrl && onOpenExternal(fileUrl)}
              className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3.5 py-2 text-[12.5px] font-medium"
            >
              <ExternalLink className="h-4 w-4" />
              浏览器打开
            </button>
          </div>
        </div>
      </div>

      <ImageLightbox
        src={lightboxSrc}
        alt={title}
        onClose={() => setLightboxSrc(null)}
        onOpenExternal={onOpenExternal}
      />
    </>
  );
}
