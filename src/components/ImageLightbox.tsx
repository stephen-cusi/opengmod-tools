import { useEffect, useState } from "react";
import {
  X,
  ZoomIn,
  ZoomOut,
  RotateCcw,
  ExternalLink,
  ImageOff,
} from "lucide-react";

interface ImageLightboxProps {
  src: string | null;
  alt?: string;
  onClose: () => void;
  onOpenExternal?: (url: string) => void;
}

const MIN_SCALE = 0.25;
const MAX_SCALE = 5;

export function ImageLightbox({
  src,
  alt = "图片预览",
  onClose,
  onOpenExternal,
}: ImageLightboxProps) {
  const [scale, setScale] = useState(1);
  const [loadFailed, setLoadFailed] = useState(false);

  useEffect(() => {
    setScale(1);
    setLoadFailed(false);
  }, [src]);

  useEffect(() => {
    if (!src) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      } else if (e.key === "+" || e.key === "=") {
        e.preventDefault();
        setScale((s) => Math.min(MAX_SCALE, Number((s + 0.25).toFixed(2))));
      } else if (e.key === "-") {
        e.preventDefault();
        setScale((s) => Math.max(MIN_SCALE, Number((s - 0.25).toFixed(2))));
      } else if (e.key === "0") {
        e.preventDefault();
        setScale(1);
      }
    };
    window.addEventListener("keydown", handleKeyDown, true);
    return () => window.removeEventListener("keydown", handleKeyDown, true);
  }, [src, onClose]);

  if (!src) return null;

  const zoomIn = () => setScale((s) => Math.min(MAX_SCALE, Number((s + 0.25).toFixed(2))));
  const zoomOut = () => setScale((s) => Math.max(MIN_SCALE, Number((s - 0.25).toFixed(2))));
  const resetZoom = () => setScale(1);

  const handleWheel = (e: React.WheelEvent) => {
    e.preventDefault();
    const delta = e.deltaY < 0 ? 0.15 : -0.15;
    setScale((s) => Math.min(MAX_SCALE, Math.max(MIN_SCALE, Number((s + delta).toFixed(2)))));
  };

  return (
    <div
      className="fixed inset-0 z-[70] flex flex-col bg-black/88 backdrop-blur-xs"
      onClick={onClose}
      onWheel={handleWheel}
      role="dialog"
      aria-modal="true"
      aria-label="图片放大预览"
    >
      {/* Top Toolbar */}
      <div
        className="flex items-center justify-between gap-3 border-b border-white/10 bg-black/55 px-4 py-2.5 text-white"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="min-w-0 flex-1 truncate text-[12.5px] font-medium text-white/90">
          {alt}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <button
            type="button"
            onClick={zoomOut}
            disabled={scale <= MIN_SCALE}
            className="rounded-lg bg-white/10 p-1.5 text-white transition-colors hover:bg-white/20 disabled:opacity-40"
            title="缩小 (-)"
            aria-label="缩小"
          >
            <ZoomOut className="h-4 w-4" />
          </button>
          <span className="min-w-[52px] text-center font-mono text-[12px] tabular-nums text-white/90">
            {Math.round(scale * 100)}%
          </span>
          <button
            type="button"
            onClick={zoomIn}
            disabled={scale >= MAX_SCALE}
            className="rounded-lg bg-white/10 p-1.5 text-white transition-colors hover:bg-white/20 disabled:opacity-40"
            title="放大 (+)"
            aria-label="放大"
          >
            <ZoomIn className="h-4 w-4" />
          </button>
          <button
            type="button"
            onClick={resetZoom}
            className="inline-flex items-center gap-1 rounded-lg bg-white/10 px-2.5 py-1.5 text-[11.5px] font-medium text-white transition-colors hover:bg-white/20"
            title="重置适应窗口 (0)"
          >
            <RotateCcw className="h-3.5 w-3.5" />
            适应
          </button>
          {onOpenExternal && (
            <button
              type="button"
              onClick={() => onOpenExternal(src)}
              className="inline-flex items-center gap-1 rounded-lg bg-white/10 px-2.5 py-1.5 text-[11.5px] font-medium text-white transition-colors hover:bg-white/20"
              title="在浏览器中打开原图"
            >
              <ExternalLink className="h-3.5 w-3.5" />
              原图
            </button>
          )}
          <button
            type="button"
            onClick={onClose}
            className="ml-1 rounded-lg bg-white/10 p-1.5 text-white transition-colors hover:bg-white/25"
            title="关闭 (Esc)"
            aria-label="关闭预览"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* Image Stage */}
      <div className="flex flex-1 items-center justify-center overflow-auto p-6">
        {loadFailed ? (
          <div
            className="flex flex-col items-center gap-2 rounded-xl border border-white/15 bg-black/50 px-8 py-6 text-white/80"
            onClick={(e) => e.stopPropagation()}
          >
            <ImageOff className="h-8 w-8 opacity-60" />
            <div className="text-[13px] font-medium">图片加载失败</div>
            <div className="max-w-md truncate font-mono text-[11px] text-white/50">
              {src}
            </div>
            {onOpenExternal && (
              <button
                type="button"
                onClick={() => onOpenExternal(src)}
                className="mt-2 inline-flex items-center gap-1.5 rounded-lg bg-white/15 px-3 py-1.5 text-[12px] font-medium text-white hover:bg-white/25"
              >
                <ExternalLink className="h-3.5 w-3.5" />
                在浏览器中打开
              </button>
            )}
          </div>
        ) : (
          <img
            src={src}
            alt={alt}
            referrerPolicy="no-referrer"
            draggable={false}
            onClick={(e) => e.stopPropagation()}
            onDoubleClick={(e) => {
              e.stopPropagation();
              setScale((s) => (s === 1 ? 2 : 1));
            }}
            onError={() => setLoadFailed(true)}
            style={{
              transform: `scale(${scale})`,
              transformOrigin: "center center",
              transition: "transform 120ms ease",
              maxWidth: scale <= 1 ? "92vw" : "none",
              maxHeight: scale <= 1 ? "82vh" : "none",
            }}
            className="rounded-md object-contain shadow-2xl select-none"
          />
        )}
      </div>
    </div>
  );
}
