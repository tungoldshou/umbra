// 日志：级别筛选 / 搜索 / 暂停 tail / 诊断摘要。tail 只在本页挂载时订阅。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Copy, FolderOpen, Pause, Play, RefreshCw, Search, Stethoscope, Terminal } from "lucide-react";
import { backend } from "@/lib/backend";
import { useBackendEvent } from "@/lib/hooks";
import { copyText } from "@/lib/hooks";
import { formatCount, cx } from "@/lib/format";
import { toastError, toastOk, toastInfo } from "@/lib/errors";
import type { LogEntry, LogErrors } from "@/lib/types";
import { useDataStore } from "@/stores/data";
import { useUiStore, type LogLevelFilter } from "@/stores/ui";
import { Card, EmptyState, ErrorState, PageHeader, Segmented, Skeleton, Toolbar, ToolbarSpacer } from "@/components/primitives";
import { LogRow } from "@/components/LogRow";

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
        <PageHeader eyebrow="LOGS" title="日志" />
        <ErrorState message="日志读取失败，请确认日志文件路径可访问。" onRetry={() => void loadLogs(300)} />
      </div>
    );
  }

  return (
    <div className="page-body">
      <PageHeader
        eyebrow="LOGS"
        title="日志"
        desc="内核日志实时 tail。离开本页会停止订阅，避免后台无谓消耗。"
        actions={
          <>
            <button type="button" className="btn" onClick={() => void backend.openLogFolder()}>
              <FolderOpen aria-hidden="true" />
              日志目录
            </button>
            <button
              type="button"
              className={cx("btn", paused && "btn-primary")}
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
              {paused ? "继续 tail" : "暂停 tail"}
            </button>
          </>
        }
      />

      <div className="grid-2-1">
        <Card
          title="实时日志"
          subtitle={
            paused
              ? `已暂停 · ${formatCount(Math.max(0, logs.length - (frozen?.length ?? logs.length)))} 条新日志`
              : `显示 ${formatCount(rows.length)} / ${formatCount(logs.length)} 行`
          }
        >
          <Toolbar className="log-toolbar">
            <div className="input-group search-input">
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
            <button
              type="button"
              className="btn btn-sm btn-ghost btn-icon"
              title="复制当前视图"
              aria-label="复制当前视图"
              onClick={() => void copyVisible()}
              disabled={rows.length === 0}
            >
              <Copy aria-hidden="true" />
            </button>
            <button
              type="button"
              className="btn btn-sm btn-ghost btn-icon"
              title="重新读取日志"
              aria-label="重新读取日志"
              onClick={() => void loadLogs(300)}
              disabled={logsStatus === "loading"}
            >
              <RefreshCw aria-hidden="true" />
            </button>
          </Toolbar>
          {logsStatus === "loading" && logs.length === 0 ? (
            <Skeleton rows={8} />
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
                className="log-view scroll"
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

        <Card
          title="诊断摘要"
          subtitle="常见报错归类"
          action={
            <button type="button" className="btn btn-sm btn-ghost" onClick={() => void loadErrors()}>
              <RefreshCw aria-hidden="true" />
              刷新
            </button>
          }
        >
          <div className="status-chips">
            <span className="status-chip" data-tone={counts.error > 0 ? "warn" : "ok"}>
              错误 <b>{formatCount(counts.error)}</b>
            </span>
            <span className="status-chip" data-tone={counts.warn > 0 ? "warn" : "ok"}>
              警告 <b>{formatCount(counts.warn)}</b>
            </span>
          </div>

          {errors == null ? (
            <Skeleton rows={3} />
          ) : errors.groups.length === 0 ? (
            <EmptyState icon={Stethoscope} title="没有发现异常" description="当前日志里没有已知的报错模式。" />
          ) : (
            <div className="log-groups">
              {errors.groups.map((group) => (
                <div key={group.title} className="log-group">
                  <div className="log-group-hd">
                    <Stethoscope aria-hidden="true" />
                    <span>{group.title}</span>
                    <span className="log-group-count mono">{group.lines.length}</span>
                  </div>
                  <div className="log-group-body mono">
                    {group.lines.slice(0, 3).map((line, index) => (
                      <div key={`${group.title}-${index}`} className="log-group-line">
                        {line}
                      </div>
                    ))}
                    {group.lines.length > 3 && <div className="log-group-more">还有 {group.lines.length - 3} 行</div>}
                  </div>
                </div>
              ))}
            </div>
          )}
        </Card>
      </div>
    </div>
  );
}
