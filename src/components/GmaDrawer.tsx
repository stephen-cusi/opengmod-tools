import { X, FileArchive, FileCode2, FolderOpen } from "lucide-react";
import type { GmaInfo } from "../types/models";
import { formatBytes, formatTimestamp } from "../utils/format";
import { StatusBadge } from "./StatusBadge";

interface GmaDrawerProps {
  open: boolean;
  loading: boolean;
  error: string | null;
  info: GmaInfo | null;
  onClose: () => void;
  onOpenFolder?: (path: string) => void;
}

export function GmaDrawer({
  open,
  loading,
  error,
  info,
  onClose,
  onOpenFolder,
}: GmaDrawerProps) {
  if (!open) return null;

  return (
    <div className="fixed inset-0 z-40 flex justify-end bg-black/45">
      <div className="flex-1" onClick={onClose} />
      <div
        className="flex h-full w-full max-w-xl flex-col border-l shadow-2xl"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border-subtle)",
        }}
      >
        {/* Header */}
        <div
          className="flex items-center justify-between border-b px-5 py-4"
          style={{ borderColor: "var(--border-subtle)" }}
        >
          <div className="flex min-w-0 items-center gap-2.5">
            <FileArchive className="h-4.5 w-4.5 shrink-0" style={{ color: "var(--accent-primary)" }} />
            <div className="min-w-0">
              <div className="truncate text-[14px] font-semibold">
                {info?.title || "GMA 只读检视"}
              </div>
              <div className="truncate font-mono text-[11px]" style={{ color: "var(--text-muted)" }}>
                {info?.path || "读取中..."}
              </div>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="btn-ghost rounded-lg p-1.5"
            aria-label="关闭抽屉"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex-1 overflow-y-auto p-5">
          {loading && (
            <div className="py-16 text-center text-[13px]" style={{ color: "var(--text-muted)" }}>
              正在解析 GMAD 文件头（只读）...
            </div>
          )}
          {!loading && error && (
            <div
              className="rounded-lg p-4 text-[12.5px]"
              style={{
                backgroundColor: "var(--status-err-soft)",
                color: "var(--status-err)",
              }}
            >
              {error}
            </div>
          )}
          {!loading && !error && info && (
            <div className="space-y-5">
              <div className="flex flex-wrap items-center gap-2">
                <StatusBadge tone="accent">GMAD v{info.version}</StatusBadge>
                {info.is_legacy_bin && <StatusBadge tone="amber">Legacy BIN</StatusBadge>}
                <StatusBadge tone="neutral">{info.files.length} 个文件</StatusBadge>
                {onOpenFolder && (
                  <button
                    type="button"
                    onClick={() => onOpenFolder(info.path)}
                    className="btn-ghost ml-auto inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-[11.5px]"
                  >
                    <FolderOpen className="h-3.5 w-3.5" />
                    在资源管理器中定位
                  </button>
                )}
              </div>

              <div className="surface-inset grid grid-cols-2 gap-3 rounded-lg p-3.5 text-[12px]">
                <div>
                  <div style={{ color: "var(--text-muted)" }}>作者</div>
                  <div className="mt-0.5 font-medium">{info.author || "未知"}</div>
                </div>
                <div>
                  <div style={{ color: "var(--text-muted)" }}>SteamID64</div>
                  <div className="mt-0.5 font-mono">{info.steamid || "--"}</div>
                </div>
                <div>
                  <div style={{ color: "var(--text-muted)" }}>插件版本</div>
                  <div className="mt-0.5 font-mono">{info.addon_version}</div>
                </div>
                <div>
                  <div style={{ color: "var(--text-muted)" }}>打包时间</div>
                  <div className="mt-0.5 tabular-nums">{formatTimestamp(info.timestamp)}</div>
                </div>
              </div>

              {info.required_content.length > 0 && (
                <div>
                  <div className="mb-1.5 text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                    依赖内容
                  </div>
                  <div className="flex flex-wrap gap-1.5">
                    {info.required_content.map((c) => (
                      <StatusBadge key={c} tone="neutral" mono>
                        {c}
                      </StatusBadge>
                    ))}
                  </div>
                </div>
              )}

              {info.description && (
                <div>
                  <div className="mb-1.5 text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                    描述信息（原始 JSON / 文本）
                  </div>
                  <pre className="code-block max-h-36 overflow-auto rounded-lg p-3 text-[11.5px] leading-relaxed whitespace-pre-wrap">
                    {info.description}
                  </pre>
                </div>
              )}

              <div>
                <div className="mb-2 flex items-center justify-between text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                  <span>文件清单（只读，不解压）</span>
                  <span className="tabular-nums" style={{ color: "var(--text-muted)" }}>
                    总计 {formatBytes(info.files.reduce((sum, f) => sum + f.size, 0))}
                  </span>
                </div>
                <div
                  className="overflow-hidden rounded-lg border"
                  style={{ borderColor: "var(--border-subtle)" }}
                >
                  <table className="w-full text-left text-[12px]">
                    <thead style={{ backgroundColor: "var(--bg-surface-2)" }}>
                      <tr style={{ color: "var(--text-muted)" }}>
                        <th className="px-3 py-2 font-medium">相对路径</th>
                        <th className="w-24 px-3 py-2 text-right font-medium">大小</th>
                        <th className="w-24 px-3 py-2 text-right font-medium">CRC32</th>
                      </tr>
                    </thead>
                    <tbody>
                      {info.files.map((file) => (
                        <tr
                          key={file.name}
                          className="border-t"
                          style={{ borderColor: "var(--border-subtle)" }}
                        >
                          <td className="px-3 py-1.5 font-mono text-[11.5px] break-all">
                            <span className="inline-flex items-center gap-1.5">
                              <FileCode2 className="h-3.5 w-3.5 shrink-0 opacity-60" />
                              {file.name}
                            </span>
                          </td>
                          <td className="px-3 py-1.5 text-right tabular-nums" style={{ color: "var(--text-secondary)" }}>
                            {formatBytes(file.size)}
                          </td>
                          <td className="px-3 py-1.5 text-right font-mono text-[11px]" style={{ color: "var(--text-muted)" }}>
                            0x{file.crc.toString(16).padStart(8, "0")}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
