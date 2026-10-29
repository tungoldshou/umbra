// 日志行：时间 + 级别 + 内容。级别用 data-level 驱动颜色，长文本单行省略（title 可看全文）。
import type { LogEntry } from "@/lib/types";

export function LogRow({ entry }: { entry: LogEntry }) {
  return (
    <div className="log-row" data-level={entry.level}>
      <span className="log-ts">{entry.ts}</span>
      <span className="log-level" data-level={entry.level}>
        {entry.level}
      </span>
      <span className="log-msg" title={entry.raw || `${entry.ts} ${entry.level} ${entry.message}`}>
        {entry.message}
      </span>
    </div>
  );
}
