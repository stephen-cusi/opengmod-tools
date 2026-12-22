import {
  LayoutDashboard,
  Play,
  ShieldCheck,
  Store,
  Puzzle,
  ScrollText,
  Settings,
  Sun,
  Moon,
  Monitor,
  Box,
} from "lucide-react";
import type { NavPage, ThemeMode } from "../types/models";

interface SidebarProps {
  activePage: NavPage;
  onSelectPage: (page: NavPage) => void;
  theme: ThemeMode;
  resolvedTheme: "dark" | "light";
  onToggleTheme: () => void;
  isPreview: boolean;
  gameRunning: boolean;
  steamLoggedIn: boolean;
  steamConnecting?: boolean;
  conflictCount: number;
}

const NAV_ITEMS: Array<{
  id: NavPage;
  label: string;
  icon: typeof LayoutDashboard;
}> = [
  { id: "dashboard", label: "概览", icon: LayoutDashboard },
  { id: "launch", label: "启动", icon: Play },
  { id: "steam", label: "Steam 服务", icon: ShieldCheck },
  { id: "workshop", label: "创意工坊", icon: Store },
  { id: "addons", label: "插件管理", icon: Puzzle },
  { id: "logs", label: "日志与诊断", icon: ScrollText },
  { id: "settings", label: "设置", icon: Settings },
];

export function Sidebar({
  activePage,
  onSelectPage,
  theme,
  resolvedTheme,
  onToggleTheme,
  isPreview,
  gameRunning,
  steamLoggedIn,
  steamConnecting = false,
  conflictCount,
}: SidebarProps) {
  return (
    <aside
      className="flex h-full w-56 shrink-0 flex-col border-r"
      style={{
        backgroundColor: "var(--bg-sidebar)",
        borderColor: "var(--border-subtle)",
      }}
    >
      {/* Brand Header */}
      <div
        className="flex items-center gap-2.5 border-b px-4 py-4"
        style={{ borderColor: "var(--border-subtle)" }}
      >
        <div
          className="flex h-8 w-8 items-center justify-center rounded-lg"
          style={{
            backgroundColor: "var(--accent-primary-soft)",
            color: "var(--accent-primary)",
          }}
        >
          <Box className="h-4.5 w-4.5" strokeWidth={2.2} />
        </div>
        <div className="min-w-0">
          <div className="truncate text-[13px] font-semibold tracking-tight">
            OpenGMod Tools
          </div>
          <div className="truncate text-[11px]" style={{ color: "var(--text-muted)" }}>
            桌面管理控制台
          </div>
        </div>
      </div>

      {/* Navigation */}
      <nav className="flex-1 space-y-0.5 overflow-y-auto px-2.5 py-3">
        {NAV_ITEMS.map((item) => {
          const Icon = item.icon;
          const active = activePage === item.id;
          return (
            <button
              key={item.id}
              type="button"
              onClick={() => onSelectPage(item.id)}
              className="group relative flex w-full items-center gap-2.5 rounded-lg px-3 py-2 text-left text-[13px] font-medium transition-colors"
              style={{
                backgroundColor: active ? "var(--accent-primary-soft)" : "transparent",
                color: active ? "var(--accent-primary)" : "var(--text-secondary)",
              }}
            >
              {active && (
                <span
                  className="absolute top-1.5 bottom-1.5 left-0 w-0.5 rounded-full"
                  style={{ backgroundColor: "var(--accent-primary)" }}
                />
              )}
              <Icon className="h-4 w-4 shrink-0" strokeWidth={active ? 2.1 : 1.8} />
              <span className="flex-1 truncate">{item.label}</span>
              {item.id === "launch" && gameRunning && (
                <span
                  className="h-2 w-2 rounded-full"
                  style={{ backgroundColor: "var(--status-ok)" }}
                  title="游戏运行中"
                />
              )}
              {item.id === "steam" && (
                <span
                  className={`h-2 w-2 rounded-full ${steamConnecting ? "animate-pulse" : ""}`}
                  style={{
                    backgroundColor: steamLoggedIn
                      ? "var(--status-ok)"
                      : steamConnecting
                        ? "var(--accent-primary)"
                        : "var(--status-warn)",
                  }}
                  title={
                    steamLoggedIn
                      ? "Steam 已登录"
                      : steamConnecting
                        ? "正在恢复 Steam 登录..."
                        : "Steam 未登录"
                  }
                />
              )}
              {item.id === "addons" && conflictCount > 0 && (
                <span
                  className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold tabular-nums"
                  style={{
                    backgroundColor: "var(--status-warn-soft)",
                    color: "var(--status-warn)",
                  }}
                  title={`检测到 ${conflictCount} 项冲突/重叠文件`}
                >
                  {conflictCount > 99 ? "99+" : conflictCount}
                </span>
              )}
            </button>
          );
        })}
      </nav>

      {/* Footer */}
      <div
        className="space-y-2 border-t p-3"
        style={{ borderColor: "var(--border-subtle)" }}
      >
        {isPreview && (
          <div
            className="rounded-md px-2.5 py-1.5 text-[11px] font-medium"
            style={{
              backgroundColor: "var(--accent-amber-soft)",
              color: "var(--accent-amber)",
            }}
          >
            浏览器预览模式（占位数据）
          </div>
        )}
        <button
          type="button"
          onClick={onToggleTheme}
          className="btn-ghost flex w-full items-center justify-between rounded-lg px-3 py-1.5 text-[12px] font-medium"
          title="点击切换：跟随系统 / 深色 / 浅色"
        >
          <span className="flex items-center gap-2">
            {theme === "system" ? (
              <Monitor className="h-3.5 w-3.5" />
            ) : theme === "dark" ? (
              <Moon className="h-3.5 w-3.5" />
            ) : (
              <Sun className="h-3.5 w-3.5" />
            )}
            {theme === "system"
              ? "跟随系统"
              : theme === "dark"
                ? "深色模式"
                : "浅色模式"}
          </span>
          <span className="text-[11px]" style={{ color: "var(--text-muted)" }}>
            {theme === "system"
              ? resolvedTheme === "dark"
                ? "当前深色"
                : "当前浅色"
              : theme === "dark"
                ? "Dark"
                : "Light"}
          </span>
        </button>
      </div>
    </aside>
  );
}
