// 日志行：时间 + 级别 + 内容。级别用 data-level 驱动颜色；长文本在行内换行，
// 不用整行省略（日志页靠滚动看全，title 兜底给未格式化的原文）。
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
