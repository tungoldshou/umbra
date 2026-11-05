export function formatBytes(bytes: number, digits = 1): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB", "PB"];
  const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const value = bytes / Math.pow(1024, i);
  const fixed = i === 0 ? 0 : value >= 100 ? 0 : value >= 10 ? 1 : digits;
  return `${value.toFixed(fixed)} ${units[i]}`;
}

export function formatRate(bytesPerSecond: number): string {
  return `${formatBytes(bytesPerSecond, 1)}/s`;
}

export interface RateParts {
  /** 数值部分，如 "6.4" */
  value: string;
  /** 单位部分，如 "MB"（不含 /s） */
  unit: string;
}

/** 把速率拆成「数值 + 单位」，供大号速率排版分别着色/缩放。 */
export function formatRateParts(bytesPerSecond: number): RateParts {
  const text = formatBytes(bytesPerSecond, 1);
  const index = text.lastIndexOf(" ");
  if (index < 0) return { value: text, unit: "B" };
  return { value: text.slice(0, index), unit: text.slice(index + 1) };
}

/** 计数用千分位（连接数、包数）。 */
export function formatCount(value: number): string {
  if (!Number.isFinite(value)) return "0";
  return Math.round(value).toLocaleString("en-US");
}

export function formatDuration(seconds: number | null | undefined): string {
  if (seconds == null || !Number.isFinite(seconds) || seconds < 0) return "—";
  const s = Math.floor(seconds);
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d} 天 ${h} 小时`;
  if (h > 0) return `${h} 小时 ${m} 分`;
  if (m > 0) return `${m} 分`;
  return `${s} 秒`;
}

export function formatClock(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "—";
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}:${String(
    d.getSeconds(),
  ).padStart(2, "0")}`;
}

export function formatTimeShort(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "—";
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

export function formatRelative(iso: string | null | undefined, now = Date.now()): string {
  if (!iso) return "—";
  const t = new Date(iso).getTime();
  if (Number.isNaN(t)) return "—";
  const diff = Math.max(0, now - t);
  if (diff < 60_000) return "刚刚";
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`;
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`;
  return `${Math.floor(diff / 86_400_000)} 天前`;
}

export type DelayTone = "ok" | "good" | "warn" | "danger" | "muted";

/**
 * 延迟色阶。
 *
 * 注意这里的 delay 是**经代理完整握手**的耗时（`proxyctl test` / Clash API 对
 * https://www.gstatic.com/generate_204 打一次请求），= 握手 + TLS + HTTP ≈ 3×RTT，
 * 不是网络 RTT。阈值因此按三倍放：洛杉矶线路 RTT ~130ms 时这里显示 ~390ms，
 * 属于正常值，不该判成红色。真正的低延迟门槛大约是 RTT 80ms（港/日/新）。
 */
export function delayTone(delay: number | null | undefined): DelayTone {
  if (delay == null || !Number.isFinite(delay)) return "muted";
  if (delay < 250) return "ok";    // RTT ≲ 80ms：港/日/新近场
  if (delay < 450) return "good";  // RTT ≲ 150ms：美西等常规海外线路
  if (delay < 800) return "warn";  // RTT ≲ 260ms：绕路或晚高峰
  return "danger";
}


/**
 * 统计一段累计计数器采样（stats.json 每条是内核累计上下行字节）的区间用量。
 *
 * 直接用 last - first 会在两种情况下归零或偏小：
 *  · 窗口内核重启过，计数器从头开始 → 差值为负；
 *  · 采样文件被轮转/清空。
 * 因此逐段累加正向差值，遇到计数器回退就把当前值当作「重启后新增」计入。
 */
export function sumCounterDeltas(
  samples: Array<{ down: number; up: number }>,
): { down: number; up: number } {
  let down = 0;
  let up = 0;
  let prev: { down: number; up: number } | null = null;
  for (const sample of samples) {
    if (prev) {
      const dd = sample.down - prev.down;
      const du = sample.up - prev.up;
      down += dd >= 0 ? dd : Math.max(0, sample.down);
      up += du >= 0 ? du : Math.max(0, sample.up);
    }
    prev = sample;
  }
  return { down, up };
}


/**
 * 图表 Y 轴刻度：统一用轴顶（max）决定单位，避免同一根轴上出现
 * 「1.5 MB / 1.1 MB / 768 KB / 384 KB」这种单位跳变。
 */
export function byteAxisLabel(value: number, max: number): string {
  const KB = 1024;
  const MB = KB * 1024;
  const GB = MB * 1024;
  const trim = (n: number, digits: number) => n.toFixed(digits).replace(/\.0+$/, "");
  if (max >= GB) return `${trim(value / GB, 1)} GB`;
  if (max >= MB) return `${trim(value / MB, 1)} MB`;
  if (max >= KB) return `${Math.round(value / KB)} KB`;
  return `${Math.round(value)} B`;
}

export function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

export function cx(...parts: Array<string | false | null | undefined>): string {
  return parts.filter(Boolean).join(" ");
}
