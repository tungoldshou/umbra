// 日志：级别筛选 / 搜索 / 暂停 tail / 诊断摘要折叠条。tail 只在本页挂载时订阅。
// 版式：页头 → 诊断摘要折叠条（默认收起）→ 全宽实时日志卡；日志区自撑满剩余高度。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  AlertTriangle,
  ChevronRight,
  Copy,
  FolderOpen,
  Pause,
  Play,
  RefreshCw,
  Search,
  Terminal,
} from "lucide-react";
import { backend } from "@/lib/backend";
import { copyText, useBackendEvent } from "@/lib/hooks";
import { formatCount } from "@/lib/format";
import { toastError, toastInfo, toastOk } from "@/lib/errors";
import type { LogEntry, LogErrors } from "@/lib/types";
import { useDataStore } from "@/stores/data";
import { useUiStore, type LogLevelFilter } from "@/stores/ui";
import {
  Card,
  EmptyState,
  ErrorState,
  IconButton,
  PageHeader,
  Segmented,
  Skeleton,
  Toolbar,
  ToolbarSpacer,
} from "@/components/primitives";
import { LogRow } from "@/components/LogRow";
import "@/styles/pages/logs.css";

const LEVEL_OPTIONS: Array<{ value: LogLevelFilter; label: string }> = [
  { value: "all", label: "全部" },
  { value: "INFO", label: "INFO" },
  { value: "WARN", label: "WARN" },
  { value: "ERROR", label: "ERROR" },
  { value: "DEBUG", label: "DEBUG" },
];

function isLogEntry(value: unknown): value is LogEntry {
  if (!value || typeof value !== "object") return false;
  const entry = value as Partial<LogEntry>;
  return typeof entry.ts === "string" && typeof entry.level === "string" && typeof entry.message === "string";
}

export function LogsPage() {
  const logs = useDataStore((state) => state.logs);
  const logsStatus = useDataStore((state) => state.logsStatus);
  const loadLogs = useDataStore((state) => state.loadLogs);
  const appendLog = useDataStore((state) => state.appendLog);

  const query = useUiStore((state) => state.logQuery);
  const level = useUiStore((state) => state.logLevel);
  const paused = useUiStore((state) => state.logPaused);
  const setQuery = useUiStore((state) => state.setLogQuery);
  const setLevel = useUiStore((state) => state.setLogLevel);
  const setPaused = useUiStore((state) => state.setLogPaused);

  const [errors, setErrors] = useState<LogErrors | null>(null);
  const [diagOpen, setDiagOpen] = useState(false);
  // 暂停时冻结渲染列表（新行仍继续进 store，恢复后一次性补齐）。
  const [frozen, setFrozen] = useState<LogEntry[] | null>(null);
  const viewRef = useRef<HTMLDivElement | null>(null);
  const [follow, setFollow] = useState(true);

  useEffect(() => {
    void loadLogs(300);
  }, [loadLogs]);

  // tail：仅本页订阅，卸载即退订。暂停时仍继续收行（渲染被 frozen 冻结）。
  // 后端可能推送单条，也可能推送一批（mock 即推送数组），这里统一归一化。
  useBackendEvent("logs", (payload) => {
    const batch = Array.isArray(payload) ? payload : [payload];
    for (const item of batch) {
      if (isLogEntry(item)) appendLog(item);
    }
  });

  const loadErrors = useCallback(async () => {
    try {
      setErrors(await backend.logErrors());
    } catch (error) {
      toastError(error, "读取诊断摘要失败");
    }
  }, []);

  useEffect(() => {
    void loadErrors();
  }, [loadErrors]);

  const source = frozen ?? logs;

  const rows = useMemo(() => {
    const keyword = query.trim().toLowerCase();
    return source.filter((entry) => {
      if (level !== "all" && entry.level.toUpperCase() !== level) return false;
      if (!keyword) return true;
      return entry.message.toLowerCase().includes(keyword) || entry.raw.toLowerCase().includes(keyword);
    });
  }, [source, query, level]);

  useEffect(() => {
    if (!follow) return;
    const el = viewRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [follow, rows]);

  const counts = useMemo(() => {
    let warn = 0;
    let error = 0;
    for (const entry of logs) {
      const upper = entry.level.toUpperCase();
      if (upper === "WARN") warn += 1;
      else if (upper === "ERROR") error += 1;
    }
    return { warn, error };
  }, [logs]);

  const pending = paused ? Math.max(0, logs.length - (frozen?.length ?? logs.length)) : 0;

  async function copyVisible() {
    if (rows.length === 0) return;
    const text = rows.map((entry) => entry.raw).join("\n");
    const ok = await copyText(text);
    if (ok) toastOk("已复制当前视图", `${rows.length} 行日志`);
    else toastInfo("复制失败", "浏览器未授予剪贴板权限");
  }

  if (logsStatus === "error" && logs.length === 0) {
    return (
      <div className="page-body">
        <PageHeader title="日志" />
        <ErrorState message="日志读取失败，请确认日志文件路径可访问。" onRetry={() => void loadLogs(300)} />
      </div>
    );
  }

  return (
    <div className="page-body logs-page fill">
      <PageHeader
        title="日志"
        desc={`实时 tail · 警告 ${counts.warn} · 错误 ${counts.error}`}
        actions={
          <>
            <button type="button" className="btn" onClick={() => void backend.openLogFolder()}>
              <FolderOpen aria-hidden="true" />
              日志目录
            </button>
            <button
              type="button"
              className="btn"
              aria-pressed={paused}
              onClick={() => {
                if (paused) {
                  setFrozen(null);
                  setPaused(false);
                } else {
                  setFrozen(logs);
                  setPaused(true);
                }
              }}
            >
              {paused ? <Play aria-hidden="true" /> : <Pause aria-hidden="true" />}
              {paused ? "继续" : "暂停"}
            </button>
          </>
        }
      />

      <section className="diag-strip" aria-label="诊断摘要">
        <div className="diag-hd">
          <button
            type="button"
            className="diag-toggle"
            aria-expanded={diagOpen}
            aria-controls="diag-body"
            onClick={() => setDiagOpen((open) => !open)}
          >
            <ChevronRight className="diag-chevron" aria-hidden="true" data-open={diagOpen} />
            <span className="diag-title">诊断摘要</span>
            <span className="diag-counts">
              <span className="status-chip" data-tone={counts.error > 0 ? "warn" : "off"}>
                <AlertCircle aria-hidden="true" />
                错误 <b>{formatCount(counts.error)}</b>
              </span>
              <span className="status-chip" data-tone={counts.warn > 0 ? "warn" : "off"}>
                <AlertTriangle aria-hidden="true" />
                警告 <b>{formatCount(counts.warn)}</b>
              </span>
            </span>
          </button>
          {diagOpen && (
            <IconButton icon={RefreshCw} label="刷新诊断摘要" onClick={() => void loadErrors()} />
          )}
        </div>

        {diagOpen && (
          <div className="diag-body" id="diag-body">
            {errors == null ? (
              <div className="diag-empty">
                <Skeleton rows={2} />
              </div>
            ) : errors.groups.length === 0 ? (
              <div className="diag-empty">当前日志里没有已知的报错模式。</div>
            ) : (
              errors.groups.map((group) => (
                <div key={group.title} className="diag-group">
                  <div className="diag-group-hd">
                    <span className="diag-group-title">{group.title}</span>
                    <span className="diag-group-count mono">{group.lines.length} 行</span>
                  </div>
                  <div className="diag-lines">
                    {group.lines.slice(0, 3).map((line, index) => (
                      <div key={`${group.title}-${index}`} className="diag-line" title={line}>
                        {line}
                      </div>
                    ))}
                    {group.lines.length > 3 && <div className="diag-more">还有 {group.lines.length - 3} 行</div>}
                  </div>
                </div>
              ))
            )}
          </div>
        )}
      </section>

      <Card
        className="log-card fill"
        bodyClassName="log-card-body"
        title="实时日志"
        subtitle={
          paused
            ? pending > 0
              ? `已暂停 · 期间新到 ${formatCount(pending)} 行，继续后补齐`
              : "已暂停 · 新日志会先暂存，继续后补齐"
            : `显示 ${formatCount(rows.length)} / ${formatCount(logs.length)} 行`
        }
      >
        <Toolbar className="log-toolbar">
          <div className="input-group">
            <Search aria-hidden="true" />
            <input
              className="input"
              type="search"
              aria-label="搜索日志"
              placeholder="搜索日志内容"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </div>
          <Segmented value={level} options={LEVEL_OPTIONS} onChange={setLevel} size="sm" ariaLabel="日志级别" />
          <ToolbarSpacer />
          <IconButton
            icon={Copy}
            label="复制当前视图"
            onClick={() => void copyVisible()}
            disabled={rows.length === 0}
          />
          <IconButton
            icon={RefreshCw}
            label="重新读取日志"
            onClick={() => void loadLogs(300)}
            disabled={logsStatus === "loading"}
          />
        </Toolbar>

        {logsStatus === "loading" && logs.length === 0 ? (
          <Skeleton rows={10} className="log-skeleton" />
        ) : rows.length === 0 ? (
          <EmptyState
            icon={Terminal}
            title={logs.length === 0 ? "还没有日志" : "没有符合条件的日志"}
            description={logs.length === 0 ? "内核启动后日志会实时出现在这里。" : "换个级别或清空搜索关键词。"}
            action={
              logs.length > 0 ? (
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => {
                    setQuery("");
                    setLevel("all");
                  }}
                >
                  清空过滤
                </button>
              ) : undefined
            }
          />
        ) : (
          <div className="log-wrap">
            <div
              className="log-view"
              tabIndex={0}
              role="log"
              aria-label="运行日志"
              data-paused={paused}
              ref={viewRef}
              onScroll={() => {
                const el = viewRef.current;
                if (!el) return;
                setFollow(el.scrollHeight - el.scrollTop - el.clientHeight < 24);
              }}
            >
              {rows.map((entry, index) => (
                <LogRow key={`${entry.ts}-${index}`} entry={entry} />
              ))}
            </div>
            {!follow && (
              <button
                type="button"
                className="btn btn-sm log-jump"
                onClick={() => {
                  setFollow(true);
                  const el = viewRef.current;
                  if (el) el.scrollTop = el.scrollHeight;
                }}
              >
                回到最新
              </button>
            )}
          </div>
        )}
      </Card>
    </div>
  );
}
