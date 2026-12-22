import type { ReactNode } from "react";
import type { LucideIcon } from "lucide-react";

interface EmptyStateProps {
  icon: LucideIcon;
  title: string;
  description: string;
  action?: ReactNode;
  tone?: "neutral" | "warn";
}

export function EmptyState({
  icon: Icon,
  title,
  description,
  action,
  tone = "neutral",
}: EmptyStateProps) {
  return (
    <div className="surface-card flex flex-col items-center justify-center rounded-xl px-6 py-12 text-center">
      <div
        className="mb-3 flex h-11 w-11 items-center justify-center rounded-xl"
        style={{
          backgroundColor:
            tone === "warn" ? "var(--status-warn-soft)" : "var(--bg-surface-2)",
          color: tone === "warn" ? "var(--status-warn)" : "var(--text-muted)",
        }}
      >
        <Icon className="h-5 w-5" />
      </div>
      <h3 className="text-[14px] font-semibold">{title}</h3>
      <p
        className="mt-1 max-w-md text-[12.5px] leading-relaxed"
        style={{ color: "var(--text-secondary)" }}
      >
        {description}
      </p>
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}
