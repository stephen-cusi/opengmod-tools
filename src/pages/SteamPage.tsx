import { useCallback, useEffect, useRef, useState } from "react";
import {
  QrCode,
  KeyRound,
  ShieldCheck,
  ShieldAlert,
  LogOut,
  RefreshCw,
  Server,
  Ticket,
  Radio,
  Lock,
  UserCheck,
  Copy,
  Terminal,
} from "lucide-react";
import { api, isTauri } from "../api/client";
import type {
  AuthTicketResult,
  IpcStatus,
  PlayerProfile,
  ServerEntry,
  SteamStatusResponse,
  UiSteamLogEntry,
} from "../types/models";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";
import { QrCodeCanvas } from "../components/QrCodeCanvas";

interface SteamPageProps {
  status: SteamStatusResponse;
  ipcStatus: IpcStatus;
  onStatusChange: () => Promise<void>;
  onNotify: (tone: "ok" | "err" | "info", message: string) => void;
}

export function SteamPage({
  status,
  ipcStatus,
  onStatusChange,
  onNotify,
}: SteamPageProps) {
  const [loginTab, setLoginTab] = useState<"qr" | "password">("qr");
  const [account, setAccount] = useState("");
  const [password, setPassword] = useState("");
  const [remember, setRemember] = useState(true);
  const [guardCode, setGuardCode] = useState("");
  const [profile, setProfile] = useState<PlayerProfile | null>(null);
  const [servers, setServers] = useState<ServerEntry[]>([]);
  const [nonVacOnly, setNonVacOnly] = useState(false);
  const [serverSearch, setServerSearch] = useState("");
  const [ticketAddr, setTicketAddr] = useState("127.0.0.1:27015");
  const [ticketResult, setTicketResult] = useState<AuthTicketResult | null>(null);
  const [qrPolling, setQrPolling] = useState(false);
  const [qrError, setQrError] = useState<string | null>(null);
  const [logs, setLogs] = useState<UiSteamLogEntry[]>([]);
  const [logError, setLogError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const onStatusChangeRef = useRef(onStatusChange);
  onStatusChangeRef.current = onStatusChange;
  const onNotifyRef = useRef(onNotify);
  onNotifyRef.current = onNotify;
  const awaitingQrUrlRef = useRef<string | null>(null);
  const awaitingQrIdRef = useRef<string | null>(null);
  const pollInFlightRef = useRef(false);

  const loggedIn = status.logged_in;
  const session = status.auth.state === "LoggedIn" ? status.auth.session : null;
  const awaitingQrUrl = status.auth.state === "AwaitingQr" ? status.auth.challenge_url : null;
  const awaitingQrId =
    status.auth.state === "AwaitingQr" ? (status.auth.challenge_id ?? status.auth.challenge_url) : null;
  awaitingQrUrlRef.current = awaitingQrUrl;
  awaitingQrIdRef.current = awaitingQrId;

  const isAuthActive =
    status.auth.state === "AwaitingQr" ||
    status.auth.state === "Connecting" ||
    status.auth.state === "AwaitingSteamGuard";

  const refreshLogs = useCallback(async () => {
    try {
      const entries = await api.steamGetLogs();
      setLogs(entries);
      setLogError(null);
    } catch (err) {
      setLogError(String(err));
    }
  }, []);

  useEffect(() => {
    void refreshLogs();
  }, [refreshLogs, status.auth.state, loggedIn]);

  useEffect(() => {
    if (!isAuthActive) return;
    const timer = setInterval(() => {
      void refreshLogs();
    }, 2000);
    return () => clearInterval(timer);
  }, [isAuthActive, refreshLogs]);

  useEffect(() => {
    if (!awaitingQrId) {
      setQrPolling(false);
      return;
    }
    setQrError(null);
    setQrPolling(true);
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const scheduleNext = () => {
      if (cancelled) return;
      timer = setTimeout(() => {
        void runPoll();
      }, 2500);
    };

    const runPoll = async () => {
      if (cancelled || pollInFlightRef.current) {
        scheduleNext();
        return;
      }
      pollInFlightRef.current = true;
      try {
        const next = await api.steamPollQrLogin(awaitingQrId);
        if (cancelled) return;
        await refreshLogs();
        if (next.logged_in) {
          setQrPolling(false);
          await onStatusChangeRef.current();
          onNotifyRef.current("ok", "Steam 扫码登录成功，在线功能已解锁");
          return;
        }
        if (next.auth.state !== "AwaitingQr") {
          setQrPolling(false);
          await onStatusChangeRef.current();
          return;
        }
        const nextUrl = next.auth.challenge_url;
        const nextId = next.auth.challenge_id ?? next.auth.challenge_url;
        if (nextUrl !== awaitingQrUrlRef.current || nextId !== awaitingQrIdRef.current) {
          const idChanged = nextId !== awaitingQrIdRef.current;
          awaitingQrUrlRef.current = nextUrl;
          awaitingQrIdRef.current = nextId;
          await onStatusChangeRef.current();
          onNotifyRef.current("info", "Steam 二维码会话已自动刷新");
          if (idChanged) return;
        }
        scheduleNext();
      } catch (err) {
        if (cancelled) return;
        setQrPolling(false);
        setQrError(String(err));
        await refreshLogs();
      } finally {
        pollInFlightRef.current = false;
      }
    };

    scheduleNext();
    return () => {
      cancelled = true;
      if (timer !== null) clearTimeout(timer);
    };
  }, [awaitingQrId, refreshLogs]);

  useEffect(() => {
    if (!loggedIn) {
      setProfile(null);
      setServers([]);
      setTicketResult(null);
      return;
    }
    void api
      .steamGetProfile()
      .then((p) => setProfile(p))
      .catch(() => setProfile(null));
  }, [loggedIn]);

  const handleStartQr = async () => {
    setBusy(true);
    setQrError(null);
    try {
      await api.steamStartQrLogin();
      await onStatusChange();
      onNotify("info", "已生成二维码登录会话，正在自动轮询确认状态");
    } catch (err) {
      setQrError(String(err));
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handlePollQrOnce = async () => {
    if (!awaitingQrId || pollInFlightRef.current) return;
    setBusy(true);
    setQrError(null);
    pollInFlightRef.current = true;
    try {
      const next = await api.steamPollQrLogin(awaitingQrId);
      await refreshLogs();
      await onStatusChange();
      if (next.logged_in) {
        setQrPolling(false);
        onNotify("ok", "Steam 扫码登录成功，在线功能已解锁");
      } else if (next.auth.state === "AwaitingQr") {
        onNotify("info", "尚未在手机端确认登录，请继续等待或重试");
      }
    } catch (err) {
      setQrPolling(false);
      setQrError(String(err));
      await refreshLogs();
      onNotify("err", String(err));
    } finally {
      pollInFlightRef.current = false;
      setBusy(false);
    }
  };

  const handleCopyLogs = async () => {
    const text = logs
      .map((entry) => {
        const ts = new Date(entry.ts_epoch_ms).toLocaleTimeString("zh-CN", { hour12: false });
        return `[${ts}] [${entry.level.toUpperCase()}] [${entry.scope}] ${entry.message}`;
      })
      .join("\n");
    try {
      await navigator.clipboard.writeText(text);
      onNotify("ok", "已复制 Steam 登录日志");
    } catch {
      onNotify("err", "复制失败，请手动选中复制");
    }
  };

  const handleCopyQrUrl = async () => {
    if (!awaitingQrUrl) return;
    try {
      await navigator.clipboard.writeText(awaitingQrUrl);
      onNotify("ok", "已复制二维码登录链接");
    } catch {
      onNotify("err", "复制失败，请手动选中复制");
    }
  };

  const handlePasswordLogin = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    try {
      await api.steamLoginPassword(account, password, remember);
      setPassword("");
      await onStatusChange();
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleSubmitGuard = async (e: React.FormEvent) => {
    e.preventDefault();
    const kind =
      status.auth.state === "AwaitingSteamGuard" ? status.auth.kind : "Totp";
    setBusy(true);
    try {
      await api.steamSubmitGuard(kind, guardCode.trim());
      setGuardCode("");
      await onStatusChange();
      onNotify("ok", "Steam 账号登录成功，在线功能已解锁");
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleLogout = async () => {
    setBusy(true);
    try {
      await api.steamLogout();
      await onStatusChange();
      onNotify("info", "已退出 Steam 登录，在线功能已重新锁定");
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleSyncVdf = async () => {
    setBusy(true);
    try {
      const res = await api.steamSyncProfileVdf();
      await onStatusChange();
      const updated = await api.steamGetProfile();
      setProfile(updated);
      onNotify("ok", `已同步到 ${res.path ?? "hl2sb_steam_profile.vdf"}`);
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleToggleIpc = async () => {
    setBusy(true);
    try {
      const next = await api.steamIpcToggle(!ipcStatus.running);
      await onStatusChange();
      onNotify(
        "ok",
        next.running
          ? `本地 IPC 已监听 ${next.bind_addr}`
          : "已停止本地 IPC 服务"
      );
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleQueryServers = async () => {
    setBusy(true);
    try {
      const list = await api.steamQueryServers({
        non_vac_only: nonVacOnly,
        search: serverSearch.trim() || undefined,
      });
      setServers(list);
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRequestTicket = async () => {
    setBusy(true);
    try {
      const result = await api.steamRequestAuthTicket(ticketAddr.trim());
      setTicketResult(result);
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="Steam 服务"
        subtitle="自建账号门控 Steam 配套服务：登录状态管理、资料 VDF 同步、本地 IPC 与非 VAC 社区服接口。"
        actions={
          <StatusBadge tone="amber">
            <ShieldAlert className="h-3 w-3" />
            VAC 保护服: 不支持
          </StatusBadge>
        }
      />

      {/* Account Gate & Session */}
      <div className="grid grid-cols-1 gap-5 lg:grid-cols-12">
        <section className="surface-card rounded-xl p-5 lg:col-span-7">
          <div className="mb-4 flex items-center justify-between">
            <div className="flex items-center gap-2">
              {loggedIn ? (
                <ShieldCheck className="h-4.5 w-4.5" style={{ color: "var(--status-ok)" }} />
              ) : status.auth.state === "Connecting" ? (
                <RefreshCw className="h-4.5 w-4.5 animate-spin" style={{ color: "var(--accent-primary)" }} />
              ) : (
                <Lock className="h-4.5 w-4.5" style={{ color: "var(--status-warn)" }} />
              )}
              <h2 className="text-[14px] font-semibold">账号登录门控</h2>
            </div>
            <StatusBadge
              tone={
                loggedIn
                  ? "ok"
                  : status.auth.state === "Connecting"
                    ? "accent"
                    : "warn"
              }
            >
              {loggedIn
                ? "已登录：在线功能已解锁"
                : status.auth.state === "Connecting"
                  ? "正在恢复 Steam 登录..."
                  : "未登录：下载与账号功能已锁定"}
            </StatusBadge>
          </div>

          {!loggedIn ? (
            <div className="space-y-4">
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
                  onClick={() => setLoginTab("qr")}
                  className="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-[12.5px] font-medium transition-colors"
                  style={{
                    backgroundColor: loginTab === "qr" ? "var(--bg-surface)" : "transparent",
                    color: loginTab === "qr" ? "var(--text-primary)" : "var(--text-muted)",
                  }}
                >
                  <QrCode className="h-3.5 w-3.5" />
                  扫码登录
                </button>
                <button
                  type="button"
                  onClick={() => setLoginTab("password")}
                  className="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-[12.5px] font-medium transition-colors"
                  style={{
                    backgroundColor:
                      loginTab === "password" ? "var(--bg-surface)" : "transparent",
                    color:
                      loginTab === "password" ? "var(--text-primary)" : "var(--text-muted)",
                  }}
                >
                  <KeyRound className="h-3.5 w-3.5" />
                  账号密码 + 令牌
                </button>
              </div>

              {status.auth.state === "AwaitingSteamGuard" ? (
                <form onSubmit={handleSubmitGuard} className="surface-inset space-y-3 rounded-lg p-4">
                  <div className="text-[13px] font-medium">
                    需要 Steam Guard 验证（{status.auth.kind}）
                  </div>
                  {status.auth.hint && (
                    <div className="text-[12px]" style={{ color: "var(--text-secondary)" }}>
                      {status.auth.hint}
                    </div>
                  )}
                  <div className="flex gap-2">
                    <input
                      type="text"
                      value={guardCode}
                      onChange={(e) => setGuardCode(e.target.value)}
                      placeholder="输入 5 位验证码"
                      className="ui-input flex-1 px-3 py-1.5 font-mono text-[13px] tracking-widest uppercase"
                      autoFocus
                    />
                    <button
                      type="submit"
                      disabled={busy || !guardCode.trim()}
                      className="btn-primary rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
                    >
                      验证并登录
                    </button>
                  </div>
                </form>
              ) : loginTab === "qr" ? (
                <div className="surface-inset space-y-3 rounded-lg p-4">
                  {status.auth.state === "AwaitingQr" ? (
                    <div className="space-y-3.5">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="text-[12.5px]" style={{ color: "var(--text-secondary)" }}>
                          请打开 Steam 手机应用扫描下方二维码确认登录：
                        </div>
                        {qrPolling ? (
                          <StatusBadge tone="accent">
                            <RefreshCw className="h-3 w-3 animate-spin" />
                            自动轮询中
                          </StatusBadge>
                        ) : (
                          <StatusBadge tone={qrError ? "err" : "neutral"}>
                            {qrError ? "轮询已停止" : "等待操作"}
                          </StatusBadge>
                        )}
                      </div>

                      <div className="flex flex-col items-center gap-3 rounded-lg py-2">
                        <QrCodeCanvas value={status.auth.challenge_url} size={208} />
                        <div className="flex flex-wrap items-center justify-center gap-2">
                          <button
                            type="button"
                            onClick={() => void handlePollQrOnce()}
                            disabled={busy}
                            className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-[12px] font-semibold"
                          >
                            <RefreshCw className="h-3.5 w-3.5" />
                            立即检查确认状态
                          </button>
                          <button
                            type="button"
                            onClick={() => void handleStartQr()}
                            disabled={busy}
                            className="btn-ghost rounded-lg px-3 py-1.5 text-[12px]"
                          >
                            重新生成会话
                          </button>
                        </div>
                      </div>

                      <div className="flex items-center gap-2">
                        <pre className="code-block flex-1 overflow-x-auto rounded-lg px-3 py-2 text-[11.5px]">
                          {status.auth.challenge_url}
                        </pre>
                        <button
                          type="button"
                          onClick={() => void handleCopyQrUrl()}
                          className="btn-ghost shrink-0 rounded-lg p-2"
                          title="复制登录链接"
                        >
                          <Copy className="h-3.5 w-3.5" />
                        </button>
                      </div>

                      {qrError && (
                        <div
                          className="rounded-lg px-3 py-2 text-[12px]"
                          style={{
                            backgroundColor: "var(--status-err-soft)",
                            color: "var(--status-err)",
                          }}
                        >
                          {qrError}
                        </div>
                      )}

                      {!isTauri() && (
                        <form onSubmit={handleSubmitGuard} className="flex gap-2 border-t pt-3" style={{ borderColor: "var(--border-subtle)" }}>
                          <input
                            type="text"
                            value={guardCode}
                            onChange={(e) => setGuardCode(e.target.value)}
                            placeholder="预览模式：输入任意 5 位字符完成模拟登录"
                            className="ui-input flex-1 px-3 py-1.5 text-[12px]"
                          />
                          <button
                            type="submit"
                            disabled={busy || guardCode.trim().length < 4}
                            className="btn-ghost rounded-lg px-3 py-1.5 text-[12px]"
                          >
                            模拟确认
                          </button>
                        </form>
                      )}
                    </div>
                  ) : (
                    <div className="flex flex-wrap items-center justify-between gap-3">
                      <div>
                        <div className="text-[13px] font-medium">使用 Steam 手机应用扫码</div>
                        <div className="mt-0.5 text-[12px]" style={{ color: "var(--text-secondary)" }}>
                          不落盘保存明文密码，仅将 Refresh Token 交由系统凭据存储托管。
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => void handleStartQr()}
                        disabled={busy}
                        className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-4 py-2 text-[12.5px] font-semibold"
                      >
                        <QrCode className="h-4 w-4" />
                        生成登录会话
                      </button>
                    </div>
                  )}
                </div>
              ) : (
                <form onSubmit={handlePasswordLogin} className="space-y-3">
                  <div>
                    <label className="mb-1 block text-[12px]" style={{ color: "var(--text-secondary)" }}>
                      Steam 账号名
                    </label>
                    <input
                      type="text"
                      value={account}
                      onChange={(e) => setAccount(e.target.value)}
                      autoComplete="username"
                      className="ui-input w-full px-3 py-1.5 text-[13px]"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[12px]" style={{ color: "var(--text-secondary)" }}>
                      密码（仅用于当次 CM 握手，绝不写入磁盘）
                    </label>
                    <input
                      type="password"
                      value={password}
                      onChange={(e) => setPassword(e.target.value)}
                      autoComplete="current-password"
                      className="ui-input w-full px-3 py-1.5 text-[13px]"
                    />
                  </div>
                  <div className="flex items-center justify-between pt-1">
                    <label className="flex cursor-pointer items-center gap-2 text-[12px]" style={{ color: "var(--text-secondary)" }}>
                      <input
                        type="checkbox"
                        checked={remember}
                        onChange={(e) => setRemember(e.target.checked)}
                        className="h-3.5 w-3.5 accent-[var(--accent-primary)]"
                      />
                      记住登录凭据（Refresh Token）
                    </label>
                    <button
                      type="submit"
                      disabled={busy || !account.trim() || !password}
                      className="btn-primary rounded-lg px-4 py-1.5 text-[12.5px] font-semibold"
                    >
                      登录
                    </button>
                  </div>
                </form>
              )}
            </div>
          ) : (
            <div className="space-y-4">
              <div className="surface-inset flex flex-wrap items-center justify-between gap-4 rounded-xl p-4">
                <div className="flex items-center gap-3.5">
                  <div
                    className="flex h-12 w-12 items-center justify-center rounded-xl"
                    style={{
                      backgroundColor: "var(--accent-primary-soft)",
                      color: "var(--accent-primary)",
                    }}
                  >
                    {profile?.avatar_data_url ? (
                      <img
                        src={profile.avatar_data_url}
                        alt="Steam 头像"
                        className="h-12 w-12 rounded-xl object-cover"
                      />
                    ) : (
                      <UserCheck className="h-6 w-6" />
                    )}
                  </div>
                  <div>
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-[15px] font-semibold">
                        {profile?.personaname ?? session?.personaname}
                      </span>
                      {session?.owns_gmod === true && (
                        <StatusBadge tone="ok">已拥有 Garry&apos;s Mod</StatusBadge>
                      )}
                      {session?.owns_gmod === false && (
                        <StatusBadge tone="err">未检测到 GMod 授权</StatusBadge>
                      )}
                    </div>
                    <div className="mt-0.5 font-mono text-[12px]" style={{ color: "var(--text-muted)" }}>
                      SteamID64: {session?.steamid64 ?? profile?.steamid64}
                    </div>
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => void handleLogout()}
                  disabled={busy}
                  className="btn-danger inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12.5px] font-medium"
                >
                  <LogOut className="h-3.5 w-3.5" />
                  退出登录
                </button>
              </div>

              <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border px-4 py-3 text-[12.5px]" style={{ borderColor: "var(--border-subtle)" }}>
                <div className="min-w-0">
                  <div className="font-medium">同步到游戏资料配置</div>
                  <div className="truncate font-mono text-[11px]" style={{ color: "var(--text-muted)" }}>
                    {status.profile_vdf_path ?? "garrysmod/cfg/hl2sb_steam_profile.vdf"}
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => void handleSyncVdf()}
                  disabled={busy}
                  className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12px] font-medium"
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  {status.profile_vdf_synced ? "重新同步 VDF" : "写入 VDF"}
                </button>
              </div>
            </div>
          )}
        </section>

        {/* IPC Service Card */}
        <section className="surface-card flex flex-col justify-between rounded-xl p-5 lg:col-span-5">
          <div className="space-y-4">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Radio
                  className="h-4.5 w-4.5"
                  style={{
                    color: ipcStatus.running ? "var(--status-ok)" : "var(--text-muted)",
                  }}
                />
                <h2 className="text-[14px] font-semibold">IPC 本地服务</h2>
              </div>
              <button
                type="button"
                onClick={() => void handleToggleIpc()}
                disabled={busy}
                className={
                  ipcStatus.running
                    ? "btn-danger rounded-lg px-3 py-1 text-[12px] font-medium"
                    : "btn-primary rounded-lg px-3 py-1 text-[12px] font-semibold"
                }
              >
                {ipcStatus.running ? "停止服务" : "启动服务"}
              </button>
            </div>

            <div className="surface-inset space-y-2 rounded-lg p-3.5 text-[12px]">
              <div className="flex justify-between gap-2">
                <span style={{ color: "var(--text-muted)" }}>监听地址（仅回环）</span>
                <span className="font-mono font-medium">
                  {ipcStatus.running ? ipcStatus.bind_addr : "未启动"}
                </span>
              </div>
              <div className="flex justify-between gap-2">
                <span style={{ color: "var(--text-muted)" }}>鉴权令牌</span>
                <span className="font-mono">
                  {ipcStatus.token_preview ?? "--"}
                </span>
              </div>
              <div className="flex justify-between gap-2">
                <span style={{ color: "var(--text-muted)" }}>VAC 保护服</span>
                <span className="font-semibold" style={{ color: "var(--accent-amber)" }}>
                  不支持
                </span>
              </div>
            </div>

            <div>
              <div className="mb-1.5 text-[11.5px] font-medium" style={{ color: "var(--text-muted)" }}>
                暴露接口（供引擎 / Android 端调用）
              </div>
              <div className="code-block space-y-1 rounded-lg p-3 text-[11.5px] leading-relaxed">
                {ipcStatus.endpoints.map((ep) => (
                  <div key={ep} className="whitespace-nowrap">
                    {ep}
                  </div>
                ))}
              </div>
            </div>
          </div>
          <p className="mt-3 text-[11.5px]" style={{ color: "var(--text-muted)" }}>
            安全约束：仅绑定 127.0.0.1 随机端口，绝不监听 0.0.0.0，所有私有端点校验 Bearer Token。
          </p>
        </section>
      </div>

      {/* Servers & Non-VAC Ticket Status */}
      <section className="surface-card rounded-xl p-5">
        <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2">
            <Server className="h-4.5 w-4.5" style={{ color: "var(--accent-primary)" }} />
            <h2 className="text-[14px] font-semibold">服务器列表与非 VAC 票据状态</h2>
          </div>
          <StatusBadge tone="neutral">{status.vac_reason}</StatusBadge>
        </div>

        {!loggedIn ? (
          <div className="surface-inset flex items-center gap-3 rounded-lg p-4 text-[12.5px]" style={{ color: "var(--text-secondary)" }}>
            <Lock className="h-4 w-4 shrink-0" style={{ color: "var(--status-warn)" }} />
            <span>请先在上方登录 Steam 账号，再查询服务器列表或检测非 VAC 票据接口状态。</span>
          </div>
        ) : (
          <div className="space-y-4">
            {/* Ticket checker */}
            <div className="surface-inset flex flex-wrap items-end gap-3 rounded-lg p-3.5">
              <div className="min-w-52 flex-1">
                <label className="mb-1 block text-[11.5px]" style={{ color: "var(--text-muted)" }}>
                  目标社区服务器地址（仅非 VAC 服）
                </label>
                <input
                  type="text"
                  value={ticketAddr}
                  onChange={(e) => setTicketAddr(e.target.value)}
                  className="ui-input w-full px-3 py-1.5 font-mono text-[12.5px]"
                />
              </div>
              <button
                type="button"
                onClick={() => void handleRequestTicket()}
                disabled={busy}
                className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-[12.5px] font-medium"
              >
                <Ticket className="h-3.5 w-3.5" />
                检测票据接口
              </button>
              {ticketResult && (
                <div className="w-full rounded-md border px-3 py-2 text-[12px]" style={{ borderColor: "var(--border-subtle)" }}>
                  <div className="flex flex-wrap items-center gap-2">
                    <StatusBadge tone={ticketResult.supported ? "ok" : "amber"}>
                      {ticketResult.supported ? "票据可用" : "暂未签发"}
                    </StatusBadge>
                    <StatusBadge tone="amber">VAC: 不支持</StatusBadge>
                  </div>
                  <div className="mt-1" style={{ color: "var(--text-secondary)" }}>
                    {ticketResult.reason}
                  </div>
                </div>
              )}
            </div>

            {/* Server query bar */}
            <div className="flex flex-wrap items-center gap-3">
              <input
                type="text"
                value={serverSearch}
                onChange={(e) => setServerSearch(e.target.value)}
                placeholder="搜索服务器名、地图或地址..."
                className="ui-input min-w-56 flex-1 px-3 py-1.5 text-[12.5px]"
              />
              <label className="flex cursor-pointer items-center gap-1.5 text-[12px]" style={{ color: "var(--text-secondary)" }}>
                <input
                  type="checkbox"
                  checked={nonVacOnly}
                  onChange={(e) => setNonVacOnly(e.target.checked)}
                  className="h-3.5 w-3.5 accent-[var(--accent-primary)]"
                />
                仅显示非 VAC 服
              </label>
              <button
                type="button"
                onClick={() => void handleQueryServers()}
                disabled={busy}
                className="btn-primary inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-[12.5px] font-semibold"
              >
                <RefreshCw className="h-3.5 w-3.5" />
                查询服务器
              </button>
            </div>

            {servers.length > 0 && (
              <div className="overflow-x-auto rounded-lg border" style={{ borderColor: "var(--border-subtle)" }}>
                <table className="w-full text-left text-[12.5px]">
                  <thead style={{ backgroundColor: "var(--bg-surface-2)", color: "var(--text-muted)" }}>
                    <tr>
                      <th className="px-3 py-2 font-medium">名称</th>
                      <th className="px-3 py-2 font-medium">地图</th>
                      <th className="px-3 py-2 font-medium">人数</th>
                      <th className="px-3 py-2 font-medium">延迟</th>
                      <th className="px-3 py-2 font-medium">安全性</th>
                      <th className="px-3 py-2 font-medium">地址</th>
                    </tr>
                  </thead>
                  <tbody>
                    {servers.map((srv) => (
                      <tr
                        key={srv.addr}
                        className="border-t"
                        style={{ borderColor: "var(--border-subtle)" }}
                      >
                        <td className="px-3 py-2 font-medium">
                          <div>{srv.name}</div>
                          {srv.reason && (
                            <div className="text-[11px]" style={{ color: "var(--accent-amber)" }}>
                              {srv.reason}
                            </div>
                          )}
                        </td>
                        <td className="px-3 py-2 font-mono text-[12px]">{srv.map}</td>
                        <td className="px-3 py-2 tabular-nums">
                          {srv.players}/{srv.max_players}
                        </td>
                        <td className="px-3 py-2 tabular-nums">{srv.ping_ms} ms</td>
                        <td className="px-3 py-2">
                          {srv.vac_secured ? (
                            <StatusBadge tone="warn">VAC（不支持）</StatusBadge>
                          ) : (
                            <StatusBadge tone="ok">非 VAC</StatusBadge>
                          )}
                        </td>
                        <td className="px-3 py-2 font-mono text-[11.5px]" style={{ color: "var(--text-muted)" }}>
                          {srv.addr}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        )}
      </section>

      {/* Live Redacted Steam Protocol & Login Logs */}
      <section className="surface-card space-y-3 rounded-xl p-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Terminal className="h-4.5 w-4.5" style={{ color: "var(--accent-primary)" }} />
            <h2 className="text-[14px] font-semibold">Steam 协议与登录日志</h2>
            {isAuthActive && <StatusBadge tone="accent">自动刷新中</StatusBadge>}
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => void refreshLogs()}
              className="btn-ghost inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[12px]"
            >
              <RefreshCw className="h-3.5 w-3.5" />
              刷新
            </button>
            <button
              type="button"
              onClick={() => void handleCopyLogs()}
              disabled={logs.length === 0}
              className="btn-ghost inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[12px]"
            >
              <Copy className="h-3.5 w-3.5" />
              复制日志
            </button>
          </div>
        </div>
        <p className="text-[11.5px]" style={{ color: "var(--text-muted)" }}>
          仅记录脱敏后的 HTTP 状态、x-eresult、轮询进度与 CM 连接结果，绝不输出密码或 Token 明文。
        </p>
        {logError && (
          <div
            className="rounded-lg px-3 py-2 text-[12px]"
            style={{
              backgroundColor: "var(--status-err-soft)",
              color: "var(--status-err)",
            }}
          >
            读取日志失败：{logError}
          </div>
        )}
        <pre className="code-block max-h-60 overflow-auto rounded-lg p-3 text-[11.5px] leading-relaxed whitespace-pre-wrap">
          {logs.length === 0
            ? "（暂无 Steam 登录日志；点击生成登录会话或登录账号后将实时显示）"
            : logs
                .map((entry) => {
                  const ts = new Date(entry.ts_epoch_ms).toLocaleTimeString("zh-CN", {
                    hour12: false,
                  });
                  return `[${ts}] [${entry.level.toUpperCase()}] [${entry.scope}] ${entry.message}`;
                })
                .join("\n")}
        </pre>
      </section>
    </div>
  );
}
