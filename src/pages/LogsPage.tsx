import { useCallback, useEffect, useMemo, useState } from "react";
import {
  RefreshCw,
  Pause,
  Play,
  Copy,
  Download,
  ChevronDown,
  ChevronRight,
  Bug,
  HardDrive,
  Cpu,
} from "lucide-react";
import { api } from "../api/client";
import type {
  CrashDumpAnalysis,
  CrashDumpEntry,
  DxvkSummary,
  LogFileInfo,
  LuaErrorGroup,
} from "../types/models";
import { formatBytes, formatHex, formatTimestamp } from "../utils/format";
import { PageHeader } from "../components/PageHeader";
import { StatusBadge } from "../components/StatusBadge";

interface LogsPageProps {
  onNotify: (tone: "ok" | "err" | "info", message: string) => void;
}

type LogTab = "engine" | "lua_errors" | "chromium" | "dxvk" | "server" | "dumps";

export function LogsPage({ onNotify }: LogsPageProps) {
  const [activeTab, setActiveTab] = useState<LogTab>("engine");
  const [files, setFiles] = useState<LogFileInfo[]>([]);
  const [selectedServerLog, setSelectedServerLog] = useState<string>("");
  const [logContent, setLogContent] = useState<string>("");
  const [luaErrors, setLuaErrors] = useState<LuaErrorGroup[]>([]);
  const [expandedLua, setExpandedLua] = useState<Set<string>>(new Set());
  const [dxvkSummary, setDxvkSummary] = useState<DxvkSummary | null>(null);
  const [dumps, setDumps] = useState<CrashDumpEntry[]>([]);
  const [analysis, setAnalysis] = useState<CrashDumpAnalysis | null>(null);
  const [analyzing, setAnalyzing] = useState<string | null>(null);
  const [autoRefresh, setAutoRefresh] = useState(false);
  const [keyword, setKeyword] = useState("");
  const [level, setLevel] = useState<"all" | "error" | "warn" | "info">("all");

  const loadMetadata = useCallback(async () => {
    const [list, errors, summary, dumpList] = await Promise.all([
      api.listLogFiles(),
      api.getLuaErrors(),
      api.getDxvkSummary(),
      api.scanCrashDumps(),
    ]);
    setFiles(list);
    setLuaErrors(errors);
    setDxvkSummary(summary);
    setDumps(dumpList);
    if (!selectedServerLog) {
      const firstSrv = list.find((f) => f.kind === "ServerLog");
      if (firstSrv) setSelectedServerLog(firstSrv.path);
    }
  }, [selectedServerLog]);

  const loadCurrentLog = useCallback(async () => {
    let target: LogFileInfo | undefined;
    if (activeTab === "engine") target = files.find((f) => f.kind === "Engine");
    else if (activeTab === "chromium") target = files.find((f) => f.kind === "Chromium");
    else if (activeTab === "dxvk") target = files.find((f) => f.kind === "Dxvk");
    else if (activeTab === "server") {
      target =
        files.find((f) => f.path === selectedServerLog) ??
        files.find((f) => f.kind === "ServerLog");
    }
    if (!target) {
      setLogContent("");
      return;
    }
    const chunk = await api.readLogTail(target.path, 131072, null);
    setLogContent(chunk.content);
  }, [activeTab, files, selectedServerLog]);

  useEffect(() => {
    void loadMetadata().catch((err) => onNotify("err", String(err)));
  }, [loadMetadata, onNotify]);

  useEffect(() => {
    if (activeTab !== "lua_errors" && activeTab !== "dumps") {
      void loadCurrentLog().catch((err) => onNotify("err", String(err)));
    }
  }, [activeTab, loadCurrentLog, onNotify]);

  useEffect(() => {
    if (!autoRefresh) return;
    const timer = setInterval(() => {
      void loadMetadata();
      if (activeTab !== "lua_errors" && activeTab !== "dumps") {
        void loadCurrentLog();
      }
    }, 3000);
    return () => clearInterval(timer);
  }, [autoRefresh, activeTab, loadMetadata, loadCurrentLog]);

  const filteredLines = useMemo(() => {
    const q = keyword.trim().toLowerCase();
    return logContent
      .split(/\r?\n/)
      .filter((line) => {
        const lower = line.toLowerCase();
        if (level === "error" && !(lower.includes("error") || lower.includes("fatal") || lower.includes("err:"))) {
          return false;
        }
        if (level === "warn" && !lower.includes("warn")) return false;
        if (level === "info" && !lower.includes("info")) return false;
        if (q && !lower.includes(q)) return false;
        return true;
      })
      .join("\n");
  }, [logContent, keyword, level]);

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(filteredLines || logContent);
      onNotify("ok", "已复制当前日志内容");
    } catch {
      onNotify("err", "复制失败");
    }
  };

  const handleExport = () => {
    const blob = new Blob([filteredLines || logContent], { type: "text/plain;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `opengmod-${activeTab}.log`;
    a.click();
    URL.revokeObjectURL(url);
    onNotify("ok", `已导出 opengmod-${activeTab}.log`);
  };

  const handleAnalyzeDump = async (path: string) => {
    setAnalyzing(path);
    try {
      const res = await api.analyzeCrashDump(path);
      setAnalysis(res);
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setAnalyzing(null);
    }
  };

  const toggleLuaExpand = (sig: string) => {
    setExpandedLua((prev) => {
      const next = new Set(prev);
      if (next.has(sig)) next.delete(sig);
      else next.add(sig);
      return next;
    });
  };

  const serverLogs = files.filter((f) => f.kind === "ServerLog");

  const tabs: Array<{ id: LogTab; label: string; count?: number }> = [
    { id: "engine", label: "engine.log" },
    { id: "lua_errors", label: "lua_errors_server.txt", count: luaErrors.length },
    { id: "chromium", label: "chromium.log" },
    { id: "dxvk", label: "hl2_launcher_d3d9.log" },
    { id: "server", label: "L-*.log", count: serverLogs.length },
    { id: "dumps", label: "崩溃转储", count: dumps.length },
  ];

  return (
    <div className="space-y-5">
      <PageHeader
        title="日志与诊断"
        subtitle="实时查看引擎日志、分组 Lua 报错、DXVK 运行摘要与崩溃转储 (.mdmp) 分析。"
        actions={
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => setAutoRefresh((v) => !v)}
              className={
                autoRefresh
                  ? "btn-primary inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12px] font-medium"
                  : "btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12px] font-medium"
              }
            >
              {autoRefresh ? <Pause className="h-3.5 w-3.5" /> : <Play className="h-3.5 w-3.5" />}
              {autoRefresh ? "暂停刷新" : "自动刷新"}
            </button>
            <button
              type="button"
              onClick={() => {
                void loadMetadata();
                if (activeTab !== "lua_errors" && activeTab !== "dumps") {
                  void loadCurrentLog();
                }
              }}
              className="btn-ghost inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-[12px] font-medium"
            >
              <RefreshCw className="h-3.5 w-3.5" />
              刷新
            </button>
          </div>
        }
      />

      {/* Tabs */}
      <div className="flex flex-wrap gap-1.5">
        {tabs.map((t) => {
          const active = activeTab === t.id;
          return (
            <button
              key={t.id}
              type="button"
              onClick={() => setActiveTab(t.id)}
              className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-[12px] font-medium transition-colors"
              style={{
                backgroundColor: active ? "var(--accent-primary-soft)" : "var(--bg-surface)",
                borderColor: active ? "var(--accent-primary)" : "var(--border-subtle)",
                color: active ? "var(--accent-primary)" : "var(--text-secondary)",
              }}
            >
              <span className={t.id !== "dumps" ? "font-mono" : ""}>{t.label}</span>
              {t.count !== undefined && t.count > 0 && (
                <span className="rounded px-1.5 text-[10.5px] tabular-nums" style={{ backgroundColor: "var(--bg-surface-2)" }}>
                  {t.count}
                </span>
              )}
            </button>
          );
        })}
      </div>

      {/* DXVK Summary Header */}
      {activeTab === "dxvk" && dxvkSummary && (
        <section className="surface-card rounded-xl p-4">
          <div className="mb-3 flex items-center gap-2 text-[13px] font-semibold">
            <Cpu className="h-4 w-4" style={{ color: "var(--accent-primary)" }} />
            DXVK 摘要信息
          </div>
          <div className="grid grid-cols-2 gap-3 text-[12px] md:grid-cols-4">
            <div className="surface-inset rounded-lg p-2.5">
              <div style={{ color: "var(--text-muted)" }}>DXVK 版本 / 架构</div>
              <div className="mt-0.5 font-mono font-medium">
                {dxvkSummary.version ?? "--"} ({dxvkSummary.arch ?? "--"})
              </div>
            </div>
            <div className="surface-inset rounded-lg p-2.5">
              <div style={{ color: "var(--text-muted)" }}>GPU 适配器</div>
              <div className="mt-0.5 truncate font-medium" title={dxvkSummary.gpu ?? ""}>
                {dxvkSummary.gpu ?? "--"}
              </div>
            </div>
            <div className="surface-inset rounded-lg p-2.5">
              <div style={{ color: "var(--text-muted)" }}>驱动版本</div>
              <div className="mt-0.5 font-mono">{dxvkSummary.driver ?? "--"}</div>
            </div>
            <div className="surface-inset rounded-lg p-2.5">
              <div style={{ color: "var(--text-muted)" }}>Vulkan API</div>
              <div className="mt-0.5 font-mono">{dxvkSummary.vulkan_api ?? "--"}</div>
            </div>
          </div>
        </section>
      )}

      {/* Lua Errors Grouped View */}
      {activeTab === "lua_errors" ? (
        <div className="space-y-3">
          {luaErrors.length === 0 ? (
            <div className="surface-card rounded-xl p-8 text-center text-[13px]" style={{ color: "var(--text-muted)" }}>
              未检测到 Lua 错误记录。
            </div>
          ) : (
            luaErrors.map((err) => {
              const expanded = expandedLua.has(err.signature);
              return (
                <div key={err.signature} className="surface-card overflow-hidden rounded-xl">
                  <button
                    type="button"
                    onClick={() => toggleLuaExpand(err.signature)}
                    className="flex w-full items-start gap-3 p-4 text-left transition-colors hover:bg-[var(--bg-surface-hover)]"
                  >
                    <span className="mt-0.5 shrink-0" style={{ color: "var(--text-muted)" }}>
                      {expanded ? (
                        <ChevronDown className="h-4 w-4" />
                      ) : (
                        <ChevronRight className="h-4 w-4" />
                      )}
                    </span>
                    <Bug className="mt-0.5 h-4 w-4 shrink-0" style={{ color: "var(--status-err)" }} />
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-mono text-[12.5px] font-medium break-all">
                          {err.message}
                        </span>
                      </div>
                      <div className="mt-1.5 flex flex-wrap items-center gap-2">
                        <StatusBadge tone="err">出现 {err.count} 次</StatusBadge>
                        <StatusBadge tone="neutral">{err.realm}</StatusBadge>
                        {err.addon_hint && (
                          <StatusBadge tone="amber" mono>
                            来源提示: {err.addon_hint}
                          </StatusBadge>
                        )}
                      </div>
                    </div>
                  </button>
                  {expanded && (
                    <div className="border-t px-4 py-3" style={{ borderColor: "var(--border-subtle)" }}>
                      <pre className="code-block overflow-x-auto rounded-lg p-3 text-[11.5px] leading-relaxed">
                        {err.stack_trace.join("\n")}
                      </pre>
                    </div>
                  )}
                </div>
              );
            })
          )}
        </div>
      ) : activeTab === "dumps" ? (
        <div className="space-y-4">
          <div className="surface-card overflow-hidden rounded-xl">
            <table className="w-full text-left text-[12.5px]">
              <thead style={{ backgroundColor: "var(--bg-surface-2)", color: "var(--text-muted)" }}>
                <tr>
                  <th className="px-4 py-2.5 font-medium">文件名</th>
                  <th className="px-4 py-2.5 font-medium">来源</th>
                  <th className="px-4 py-2.5 text-right font-medium">大小</th>
                  <th className="px-4 py-2.5 font-medium">修改时间</th>
                  <th className="w-32 px-4 py-2.5 text-right font-medium">分析</th>
                </tr>
              </thead>
              <tbody>
                {dumps.length === 0 ? (
                  <tr>
                    <td
                      colSpan={5}
                      className="px-4 py-10 text-center"
                      style={{ color: "var(--text-muted)" }}
                    >
                      未发现 .mdmp 崩溃转储文件
                    </td>
                  </tr>
                ) : (
                  dumps.map((d) => (
                    <tr
                      key={d.path}
                      className="border-t"
                      style={{ borderColor: "var(--border-subtle)" }}
                    >
                      <td className="px-4 py-2.5">
                        <div className="flex items-center gap-2 font-mono text-[12px] font-medium">
                          <HardDrive className="h-3.5 w-3.5 opacity-70" />
                          {d.name}
                        </div>
                        <div className="mt-0.5 truncate font-mono text-[11px]" style={{ color: "var(--text-muted)" }}>
                          {d.path}
                        </div>
                      </td>
                      <td className="px-4 py-2.5">
                        <StatusBadge tone="neutral" mono>
                          {d.source}
                        </StatusBadge>
                      </td>
                      <td className="px-4 py-2.5 text-right tabular-nums">
                        {formatBytes(d.size_bytes)}
                      </td>
                      <td className="px-4 py-2.5 tabular-nums" style={{ color: "var(--text-secondary)" }}>
                        {formatTimestamp(d.modified_at)}
                      </td>
                      <td className="px-4 py-2.5 text-right">
                        <button
                          type="button"
                          disabled={analyzing === d.path}
                          onClick={() => void handleAnalyzeDump(d.path)}
                          className="btn-primary rounded-md px-3 py-1 text-[11.5px] font-semibold"
                        >
                          {analyzing === d.path ? "分析中..." : "运行分析"}
                        </button>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>

          {analysis && (
            <section className="surface-card space-y-4 rounded-xl p-5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="text-[13.5px] font-semibold">崩溃转储报告（内置 Minidump 解析器）</div>
                <div className="flex items-center gap-2">
                  {analysis.report && (
                    <StatusBadge tone="accent" mono>
                      {analysis.report.arch}
                    </StatusBadge>
                  )}
                  <StatusBadge tone={analysis.ok ? "ok" : "err"}>
                    {analysis.ok ? "解析完成" : "解析失败"}
                  </StatusBadge>
                </div>
              </div>

              <div className="text-[12.5px]" style={{ color: "var(--text-secondary)" }}>
                {analysis.summary}
              </div>

              {analysis.report && (
                <div className="space-y-4">
                  <div className="grid grid-cols-2 gap-3 text-[12px] md:grid-cols-4">
                    <div className="surface-inset rounded-lg p-3">
                      <div style={{ color: "var(--text-muted)" }}>目标架构</div>
                      <div className="mt-0.5 font-mono font-semibold">
                        {analysis.report.arch}
                      </div>
                    </div>
                    <div className="surface-inset rounded-lg p-3">
                      <div style={{ color: "var(--text-muted)" }}>系统版本</div>
                      <div className="mt-0.5 font-mono">
                        {analysis.report.os_version ?? "--"}
                      </div>
                    </div>
                    <div className="surface-inset rounded-lg p-3">
                      <div style={{ color: "var(--text-muted)" }}>转储流 / 模块数</div>
                      <div className="mt-0.5 font-mono tabular-nums">
                        {analysis.report.stream_count} / {analysis.report.module_count}
                      </div>
                    </div>
                    <div className="surface-inset rounded-lg p-3">
                      <div style={{ color: "var(--text-muted)" }}>转储时间</div>
                      <div className="mt-0.5 tabular-nums">
                        {formatTimestamp(analysis.report.timestamp_epoch)}
                      </div>
                    </div>
                  </div>

                  {analysis.report.exception && (
                    <div
                      className="rounded-lg border p-3.5 text-[12.5px]"
                      style={{
                        backgroundColor: "var(--status-err-soft)",
                        borderColor: "rgba(251, 113, 133, 0.3)",
                      }}
                    >
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-mono font-semibold" style={{ color: "var(--status-err)" }}>
                          {analysis.report.exception.code_name}
                        </span>
                        <StatusBadge tone="err" mono>
                          {formatHex(analysis.report.exception.code, 8)}
                        </StatusBadge>
                        <StatusBadge tone="neutral" mono>
                          TID {analysis.report.exception.thread_id}
                        </StatusBadge>
                      </div>
                      <div className="mt-2 grid grid-cols-1 gap-2 font-mono text-[12px] md:grid-cols-2">
                        <div>
                          <span style={{ color: "var(--text-muted)" }}>异常地址：</span>
                          {formatHex(analysis.report.exception.address)}
                        </div>
                        <div>
                          <span style={{ color: "var(--text-muted)" }}>故障模块：</span>
                          {analysis.report.exception.fault_module
                            ? `${analysis.report.exception.fault_module}${
                                analysis.report.exception.fault_offset !== null
                                  ? ` + ${formatHex(analysis.report.exception.fault_offset)}`
                                  : ""
                              }`
                            : "未能定位模块"}
                        </div>
                      </div>
                    </div>
                  )}

                  {analysis.report.modules.length > 0 && (
                    <div>
                      <div className="mb-2 text-[12px] font-medium" style={{ color: "var(--text-secondary)" }}>
                        已加载模块（共 {analysis.report.module_count} 个，显示前 {analysis.report.modules.length} 项）
                      </div>
                      <div
                        className="max-h-56 overflow-auto rounded-lg border"
                        style={{ borderColor: "var(--border-subtle)" }}
                      >
                        <table className="w-full text-left text-[12px]">
                          <thead style={{ backgroundColor: "var(--bg-surface-2)", color: "var(--text-muted)" }}>
                            <tr>
                              <th className="px-3 py-1.5 font-medium">模块名称</th>
                              <th className="px-3 py-1.5 font-medium">基址</th>
                              <th className="px-3 py-1.5 text-right font-medium">大小</th>
                            </tr>
                          </thead>
                          <tbody>
                            {analysis.report.modules.map((mod, idx) => (
                              <tr
                                key={`${mod.name}-${idx}`}
                                className="border-t"
                                style={{ borderColor: "var(--border-subtle)" }}
                              >
                                <td className="px-3 py-1.5 font-mono text-[11.5px] break-all">
                                  {mod.name}
                                </td>
                                <td className="px-3 py-1.5 font-mono text-[11.5px]" style={{ color: "var(--text-secondary)" }}>
                                  {formatHex(mod.base_addr)}
                                </td>
                                <td className="px-3 py-1.5 text-right tabular-nums" style={{ color: "var(--text-secondary)" }}>
                                  {formatBytes(mod.size)}
                                </td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>
                    </div>
                  )}
                </div>
              )}

              {analysis.output && (
                <pre className="code-block max-h-60 overflow-auto rounded-lg p-3 text-[11.5px] leading-relaxed whitespace-pre-wrap">
                  {analysis.output}
                </pre>
              )}
            </section>
          )}
        </div>
      ) : (
        <div className="space-y-3">
          {/* Toolbar */}
          <div className="surface-card flex flex-wrap items-center gap-2.5 rounded-xl p-3">
            {activeTab === "server" && serverLogs.length > 0 && (
              <select
                value={selectedServerLog}
                onChange={(e) => setSelectedServerLog(e.target.value)}
                className="ui-input px-2.5 py-1.5 font-mono text-[12px]"
              >
                {serverLogs.map((f) => (
                  <option key={f.path} value={f.path}>
                    {f.name}
                  </option>
                ))}
              </select>
            )}
            <input
              type="text"
              value={keyword}
              onChange={(e) => setKeyword(e.target.value)}
              placeholder="关键字过滤..."
              className="ui-input min-w-48 flex-1 px-3 py-1.5 text-[12.5px]"
            />
            <select
              value={level}
              onChange={(e) => setLevel(e.target.value as typeof level)}
              className="ui-input px-2.5 py-1.5 text-[12px]"
            >
              <option value="all">全部级别</option>
              <option value="error">ERROR / FATAL</option>
              <option value="warn">WARN</option>
              <option value="info">INFO</option>
            </select>
            <button
              type="button"
              onClick={() => void handleCopy()}
              className="btn-ghost inline-flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-[12px]"
            >
              <Copy className="h-3.5 w-3.5" />
              复制
            </button>
            <button
              type="button"
              onClick={handleExport}
              className="btn-ghost inline-flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-[12px]"
            >
              <Download className="h-3.5 w-3.5" />
              导出
            </button>
          </div>

          <pre className="code-block h-[420px] overflow-auto rounded-xl border p-4 text-[12px] leading-relaxed whitespace-pre-wrap" style={{ borderColor: "var(--border-subtle)" }}>
            {filteredLines || "（暂无匹配日志输出）"}
          </pre>
        </div>
      )}
    </div>
  );
}
