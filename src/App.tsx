import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, isTauri } from "./api/client";
import type {
  AddonEntry,
  AppConfig,
  AppStateSummary,
  ConflictReport,
  DxvkConf,
  GameConnectionStatus,
  LaunchProfile,
  MountCfg,
  NavPage,
  NavigatePayload,
  SteamStatusResponse,
  ThemeMode,
} from "./types/models";
import { Sidebar } from "./components/Sidebar";
import { ToastContainer, type ToastItem } from "./components/Toast";
import { DashboardPage } from "./pages/DashboardPage";
import { LaunchPage } from "./pages/LaunchPage";
import { SteamPage } from "./pages/SteamPage";
import { WorkshopPage } from "./pages/WorkshopPage";
import { AddonsPage } from "./pages/AddonsPage";
import { LogsPage } from "./pages/LogsPage";
import { SettingsPage } from "./pages/SettingsPage";

const EMPTY_CONFLICTS: ConflictReport = {
  duplicate_workshop_ids: [],
  broken_links: [],
  overlapping_paths: [],
};

function resolveThemeMode(mode: ThemeMode): "dark" | "light" {
  if (mode === "dark" || mode === "light") return mode;
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  return "dark";
}

function applyThemeToDocument(resolved: "dark" | "light") {
  const root = document.documentElement;
  if (resolved === "dark") root.classList.add("dark");
  else root.classList.remove("dark");
  root.dataset.theme = resolved;
  root.style.colorScheme = resolved;
}

const NAV_PAGES: ReadonlySet<string> = new Set<NavPage>([
  "dashboard",
  "launch",
  "steam",
  "workshop",
  "addons",
  "logs",
  "settings",
]);

function isNavPage(value: unknown): value is NavPage {
  return typeof value === "string" && NAV_PAGES.has(value);
}

export function App() {
  const [activePage, setActivePage] = useState<NavPage>("dashboard");
  const [theme, setTheme] = useState<ThemeMode>("system");
  const [resolvedTheme, setResolvedTheme] = useState<"dark" | "light">(() =>
    resolveThemeMode("system")
  );
  const [appState, setAppState] = useState<AppStateSummary | null>(null);
  const [dxvk, setDxvk] = useState<DxvkConf | null>(null);
  const [addons, setAddons] = useState<AddonEntry[]>([]);
  const [conflicts, setConflicts] = useState<ConflictReport>(EMPTY_CONFLICTS);
  const [mountCfg, setMountCfg] = useState<MountCfg | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const [gameConnection, setGameConnection] = useState<GameConnectionStatus | null>(null);
  const [workshopFocus, setWorkshopFocus] = useState<{ id: string; seq: number } | null>(null);

  const preview = !isTauri();

  const notify = useCallback((tone: "ok" | "err" | "info", message: string) => {
    const id = `${Date.now()}-${Math.random().toString(16).slice(2)}`;
    setToasts((prev) => [...prev.slice(-3), { id, tone, message }]);
    setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 3600);
  }, []);

  const dismissToast = useCallback((id: string) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const refreshAll = useCallback(async () => {
    try {
      const [stateRes, dxvkRes, addonList, conflictReport, mount] = await Promise.all([
        api.getAppState(),
        api.getDxvkConf().catch(() => null),
        api.scanAddons().catch(() => [] as AddonEntry[]),
        api.detectAddonConflicts().catch(() => EMPTY_CONFLICTS),
        api.getMountCfg().catch(() => null),
      ]);
      setAppState(stateRes);
      setDxvk(dxvkRes);
      setAddons(addonList);
      setConflicts(conflictReport);
      setMountCfg(mount);
      setLoadError(null);
      if (
        stateRes.config.theme === "system" ||
        stateRes.config.theme === "light" ||
        stateRes.config.theme === "dark"
      ) {
        setTheme(stateRes.config.theme);
      }
    } catch (err) {
      setLoadError(String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshAll();
  }, [refreshAll]);

  const applyNavigation = useCallback((payload: NavigatePayload | null | undefined) => {
    if (!payload) return;
    if (isNavPage(payload.tab)) {
      setActivePage(payload.tab);
    }
    const workshopId = typeof payload.workshop_id === "string" ? payload.workshop_id : "";
    if (/^\d+$/.test(workshopId) && workshopId !== "0") {
      setActivePage("workshop");
      setWorkshopFocus((prev) => ({ id: workshopId, seq: (prev?.seq ?? 0) + 1 }));
    }
  }, []);

  // Listen for backend navigation/notice events and consume start-up navigation args
  useEffect(() => {
    if (!isTauri()) return;
    let cancelled = false;
    const unlisteners: Array<() => void> = [];

    void (async () => {
      try {
        const offNavigate = await listen<NavigatePayload>("ogm://navigate", (event) => {
          applyNavigation(event.payload);
        });
        if (cancelled) offNavigate();
        else unlisteners.push(offNavigate);

        const offNotice = await listen<{ tone?: "ok" | "err" | "info"; message?: string }>(
          "ogm://notice",
          (event) => {
            if (event.payload?.message) {
              notify(event.payload.tone ?? "info", event.payload.message);
            }
          }
        );
        if (cancelled) offNotice();
        else unlisteners.push(offNotice);

        const offSteamStatus = await listen<SteamStatusResponse | undefined>(
          "ogm://steam-status",
          (event) => {
            const payload = event.payload;
            if (payload && typeof payload.logged_in === "boolean" && payload.auth) {
              setAppState((prev) =>
                prev
                  ? {
                      ...prev,
                      steam_status: payload,
                      ipc_status: { ...prev.ipc_status, logged_in: payload.logged_in },
                    }
                  : prev
              );
            }
            void Promise.all([
              api.steamGetStatus(),
              api.steamIpcStatus().catch(() => null),
            ])
              .then(([st, ipc]) => {
                if (cancelled) return;
                setAppState((prev) =>
                  prev
                    ? {
                        ...prev,
                        steam_status: st,
                        ipc_status: ipc ?? { ...prev.ipc_status, logged_in: st.logged_in },
                      }
                    : prev
                );
              })
              .catch(() => undefined);
          }
        );
        if (cancelled) offSteamStatus();
        else unlisteners.push(offSteamStatus);
      } catch {
        // Listener registration failures should not break the workspace
      }
    })();

    void api
      .takePendingNavigation()
      .then((pending) => applyNavigation(pending))
      .catch(() => undefined);

    return () => {
      cancelled = true;
      for (const off of unlisteners) off();
    };
  }, [applyNavigation, notify]);

  // Poll game connection status while the workspace is loaded
  const hasAppState = appState !== null;
  useEffect(() => {
    if (!hasAppState) return;
    let cancelled = false;
    const poll = () => {
      void api
        .getGameConnectionStatus()
        .then((status) => {
          if (!cancelled) setGameConnection(status);
        })
        .catch(() => undefined);
    };
    poll();
    const timer = setInterval(poll, 3000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [hasAppState]);

  useEffect(() => {
    const sync = () => {
      const next = resolveThemeMode(theme);
      setResolvedTheme(next);
      applyThemeToDocument(next);
    };
    sync();
    if (
      theme !== "system" ||
      typeof window === "undefined" ||
      typeof window.matchMedia !== "function"
    ) {
      return;
    }
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => sync();
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, [theme]);

  // Safety poll while backend auto-restore is in Connecting state (max 20s)
  const isSteamConnecting = appState?.steam_status.auth.state === "Connecting";
  useEffect(() => {
    if (!isSteamConnecting) return;
    let cancelled = false;
    let ticks = 0;
    const timer = setInterval(() => {
      ticks += 1;
      if (cancelled || ticks > 10) {
        clearInterval(timer);
        return;
      }
      void api
        .steamGetStatus()
        .then((st) => {
          if (cancelled) return;
          setAppState((prev) =>
            prev
              ? {
                  ...prev,
                  steam_status: st,
                  ipc_status: { ...prev.ipc_status, logged_in: st.logged_in },
                }
              : prev
          );
          if (st.auth.state !== "Connecting") {
            clearInterval(timer);
          }
        })
        .catch(() => undefined);
    }, 2000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [isSteamConnecting]);

  // Poll running game timer when active
  useEffect(() => {
    if (!appState?.running_game.running) return;
    const timer = setInterval(() => {
      void api
        .getRunningGame()
        .then((rg) => {
          setAppState((prev) => (prev ? { ...prev, running_game: rg } : prev));
        })
        .catch(() => undefined);
    }, 1000);
    return () => clearInterval(timer);
  }, [appState?.running_game.running]);

  const handleSetTheme = (next: ThemeMode) => {
    setTheme(next);
    if (appState) {
      setAppState((prev) =>
        prev ? { ...prev, config: { ...prev.config, theme: next } } : prev
      );
      void api
        .saveConfig({ ...appState.config, theme: next })
        .catch(() => undefined);
    }
  };

  const handleCycleTheme = () => {
    const next: ThemeMode =
      theme === "system" ? "dark" : theme === "dark" ? "light" : "system";
    handleSetTheme(next);
  };

  const handleSaveConfig = async (next: AppConfig) => {
    const saved = await api.saveConfig(next);
    setAppState((prev) => (prev ? { ...prev, config: saved } : prev));
  };

  const handleLaunch = async (profile: LaunchProfile) => {
    setBusy(true);
    try {
      const rg = await api.launchGame(profile);
      setAppState((prev) => (prev ? { ...prev, running_game: rg } : prev));
      notify("ok", `已启动游戏（PID ${rg.pid ?? "--"}）`);
    } catch (err) {
      notify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleQuickLaunch = () => {
    if (!appState) return;
    const activeProfile =
      appState.config.profiles.find((p) => p.id === appState.config.active_profile_id) ??
      appState.config.profiles[0];
    if (activeProfile) void handleLaunch(activeProfile);
  };

  const handleStopGame = async () => {
    setBusy(true);
    try {
      await api.stopGame();
      await refreshAll();
      notify("info", "已停止游戏进程");
    } catch (err) {
      notify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleSaveDxvk = async (rawContent: string) => {
    const updated = await api.saveDxvkConf(rawContent);
    setDxvk(updated);
  };

  const handleOpenRoot = () => {
    const root =
      appState?.config.instances.find((i) => i.id === appState.config.active_instance_id)
        ?.root_path ?? appState?.layout?.root_path;
    if (root) void api.openPath(root).catch((err) => notify("err", String(err)));
  };

  const conflictCount =
    conflicts.duplicate_workshop_ids.length +
    conflicts.broken_links.length +
    conflicts.overlapping_paths.length;

  return (
    <div className="flex h-screen w-screen overflow-hidden" style={{ backgroundColor: "var(--bg-app)" }}>
      <Sidebar
        activePage={activePage}
        onSelectPage={setActivePage}
        theme={theme}
        resolvedTheme={resolvedTheme}
        onToggleTheme={handleCycleTheme}
        isPreview={preview}
        gameRunning={Boolean(appState?.running_game.running)}
        steamLoggedIn={Boolean(appState?.steam_status.logged_in)}
        steamConnecting={appState?.steam_status.auth.state === "Connecting"}
        conflictCount={conflictCount}
      />

      <main className="flex-1 overflow-y-auto px-7 py-6">
        <div className="mx-auto max-w-6xl">
          {loading ? (
            <div className="py-24 text-center text-[13px]" style={{ color: "var(--text-muted)" }}>
              正在加载 OpenGMod Tools 工作区...
            </div>
          ) : loadError || !appState ? (
            <div className="surface-card rounded-xl p-6">
              <div className="text-[14px] font-semibold" style={{ color: "var(--status-err)" }}>
                初始化失败
              </div>
              <pre className="code-block mt-3 rounded-lg p-3 text-[12px]">{loadError}</pre>
              <button
                type="button"
                onClick={() => void refreshAll()}
                className="btn-primary mt-4 rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
              >
                重试
              </button>
            </div>
          ) : (
            <>
              {activePage === "dashboard" && (
                <DashboardPage
                  state={appState}
                  gameConnection={gameConnection}
                  busy={busy}
                  onRefresh={() => void refreshAll()}
                  onNavigate={setActivePage}
                  onQuickLaunch={handleQuickLaunch}
                  onStopGame={() => void handleStopGame()}
                  onOpenRoot={handleOpenRoot}
                />
              )}
              {activePage === "launch" && (
                <LaunchPage
                  config={appState.config}
                  layout={appState.layout}
                  dxvk={dxvk}
                  runningGame={appState.running_game}
                  onSaveConfig={handleSaveConfig}
                  onLaunch={handleLaunch}
                  onStop={handleStopGame}
                  onSaveDxvk={handleSaveDxvk}
                  onNotify={notify}
                />
              )}
              {activePage === "steam" && (
                <SteamPage
                  status={appState.steam_status}
                  ipcStatus={appState.ipc_status}
                  onStatusChange={refreshAll}
                  onNotify={notify}
                />
              )}
              {activePage === "workshop" && (
                <WorkshopPage
                  steamStatus={appState.steam_status}
                  steamInstallPath={appState.config.steam_install_path}
                  onGoToSteam={() => setActivePage("steam")}
                  onGoToSettings={() => setActivePage("settings")}
                  onAddonsChanged={() => void refreshAll()}
                  onNotify={notify}
                  focusWorkshopId={workshopFocus?.id ?? null}
                  focusWorkshopSeq={workshopFocus?.seq ?? 0}
                />
              )}
              {activePage === "addons" && (
                <AddonsPage
                  addons={addons}
                  conflicts={conflicts}
                  mountCfg={mountCfg}
                  onRefresh={refreshAll}
                  onNotify={notify}
                />
              )}
              {activePage === "logs" && <LogsPage onNotify={notify} />}
              {activePage === "settings" && (
                <SettingsPage
                  config={appState.config}
                  ipcStatus={appState.ipc_status}
                  gameConnection={gameConnection}
                  theme={theme}
                  resolvedTheme={resolvedTheme}
                  onSetTheme={handleSetTheme}
                  onSaveConfig={handleSaveConfig}
                  onNotify={notify}
                />
              )}
            </>
          )}
        </div>
      </main>

      <ToastContainer toasts={toasts} onDismiss={dismissToast} />
    </div>
  );
}

export default App;
