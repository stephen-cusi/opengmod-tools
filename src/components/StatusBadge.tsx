import type { ReactNode } from "react";

type BadgeTone = "neutral" | "accent" | "amber" | "ok" | "warn" | "err";

interface StatusBadgeProps {
  tone?: BadgeTone;
  children: ReactNode;
  mono?: boolean;
}

const TONE_MAP: Record<BadgeTone, { bg: string; fg: string }> = {
  neutral: { bg: "var(--bg-surface-2)", fg: "var(--text-secondary)" },
  accent: { bg: "var(--accent-primary-soft)", fg: "var(--accent-primary)" },
  amber: { bg: "var(--accent-amber-soft)", fg: "var(--accent-amber)" },
  ok: { bg: "var(--status-ok-soft)", fg: "var(--status-ok)" },
  warn: { bg: "var(--status-warn-soft)", fg: "var(--status-warn)" },
  err: { bg: "var(--status-err-soft)", fg: "var(--status-err)" },
};

export function StatusBadge({ tone = "neutral", children, mono = false }: StatusBadgeProps) {
  const style = TONE_MAP[tone];
  return (
    <span
      className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium whitespace-nowrap ${
        mono ? "font-mono" : ""
      }`}
      style={{ backgroundColor: style.bg, color: style.fg }}
    >
      {children}
    </span>
  );
}
