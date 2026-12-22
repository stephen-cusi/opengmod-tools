import { CheckCircle2, AlertTriangle, Info, X } from "lucide-react";

export interface ToastItem {
  id: string;
  tone: "ok" | "err" | "info";
  message: string;
}

interface ToastContainerProps {
  toasts: ToastItem[];
  onDismiss: (id: string) => void;
}

export function ToastContainer({ toasts, onDismiss }: ToastContainerProps) {
  if (toasts.length === 0) return null;
  return (
    <div className="pointer-events-none fixed right-5 bottom-5 z-50 flex flex-col gap-2">
      {toasts.map((toast) => {
        const Icon =
          toast.tone === "ok"
            ? CheckCircle2
            : toast.tone === "err"
              ? AlertTriangle
              : Info;
        const color =
          toast.tone === "ok"
            ? "var(--status-ok)"
            : toast.tone === "err"
              ? "var(--status-err)"
              : "var(--accent-primary)";
        return (
          <div
            key={toast.id}
            className="surface-card pointer-events-auto flex max-w-sm items-center gap-2.5 rounded-lg px-3.5 py-2.5 text-[12.5px] shadow-lg"
            style={{ borderColor: "var(--border-strong)" }}
          >
            <Icon className="h-4 w-4 shrink-0" style={{ color }} />
            <span className="flex-1 break-words">{toast.message}</span>
            <button
              type="button"
              onClick={() => onDismiss(toast.id)}
              className="rounded p-0.5 opacity-70 hover:opacity-100"
              aria-label="关闭通知"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        );
      })}
    </div>
  );
}
