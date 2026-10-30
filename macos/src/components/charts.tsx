// 手写 SVG 面积图：渐变面积 + 横向网格 + hover 十字线与数值提示。
// 不引图表库（不新增依赖），宽度由容器实测，坐标按像素绘制保证线条清晰。
import { useId, useMemo, useState } from "react";
import { cx } from "@/lib/format";
import { useMeasure } from "@/lib/hooks";

export interface AreaChartSeries {
  key: string;
  label: string;
  tone: "down" | "up";
}

export interface AreaChartPoint {
  /** epoch 毫秒 */
  at: number;
  /** 系列 key -> 数值 */
  values: Record<string, number>;
}

interface AreaChartProps {
  points: AreaChartPoint[];
  series: AreaChartSeries[];
  height?: number;
  /** 数值格式化（提示框） */
  formatValue: (value: number) => string;
  /** y 轴刻度格式化，默认与 formatValue 相同 */
  formatAxis?: (value: number) => string;
  /** 时间轴格式化 */
  formatTime: (at: number) => string;
  /** 空态文案 */
  emptyHint?: string;
  /** 无障碍名称（图里画的是什么），默认「流量趋势图」 */
  label?: string;
  className?: string;
  gridLines?: number;
}

const PAD = { top: 12, right: 10, bottom: 22, left: 48 };

/** 把最大值抬到 1/2/5 × 10^k 的整刻度，避免 y 轴出现 6.37 MB 这种刻度。 */
function niceCeil(value: number): number {
  if (!Number.isFinite(value) || value <= 0) return 1;
  // 轴标签用 formatBytes（1024 进制），所以上限也按 1/2/4/8 × 2^k 取整，
  // 否则会出现「轴顶 4.8 MB、峰值 2.0 MB/s」这种看着自相矛盾的组合。
  const exp = Math.floor(Math.log2(value));
  const base = Math.pow(2, exp);
  for (const step of [1, 2, 4, 8]) {
    const candidate = step * base;
    if (candidate >= value) return candidate;
  }
  return 16 * base;
}

function toneColor(tone: "down" | "up"): string {
  return tone === "up" ? "var(--chart-up)" : "var(--chart-down)";
}

function toneFill(tone: "down" | "up"): string {
  return tone === "up" ? "var(--chart-fill-up)" : "var(--chart-fill-down)";
}

export function AreaChart({
  points,
  series,
  height = 180,
  formatValue,
  formatAxis,
  formatTime,
  emptyHint = "暂无采样数据",
  label,
  className,
  gridLines = 4,
}: AreaChartProps) {
  const gid = useId().replace(/:/g, "");
  const [wrapRef, size] = useMeasure<HTMLDivElement>();
  const [hover, setHover] = useState<number | null>(null);

  const width = Math.max(size.width, 0);
  const innerW = Math.max(width - PAD.left - PAD.right, 0);
  const innerH = Math.max(height - PAD.top - PAD.bottom, 0);

  // 按真实时间排序、同一毫秒去重：休眠唤醒后采样可能来自不同批次，传进来的顺序不保证，
  // 拿索引当横轴会把曲线画歪。
  const pts = useMemo(() => {
    const out: AreaChartPoint[] = [];
    for (const point of [...points].sort((a, b) => a.at - b.at)) {
      const last = out[out.length - 1];
      if (last && last.at === point.at) out[out.length - 1] = point;
      else out.push(point);
    }
    return out;
  }, [points]);

  const { t0, t1 } = useMemo(() => {
    if (pts.length === 0) return { t0: 0, t1: 1 };
    const start = pts[0].at;
    const end = pts[pts.length - 1].at;
    return { t0: start, t1: end > start ? end : start + 1 };
  }, [pts]);

  const max = useMemo(() => {
    let peak = 0;
    for (const point of pts) {
      for (const item of series) peak = Math.max(peak, point.values[item.key] ?? 0);
    }
    return niceCeil(peak);
  }, [pts, series]);

  // 机器休眠会留下几小时到几天的空洞：超过 max(15 分钟, 3×中位间隔) 就断开，
  // 否则一条斜直线会把「没数据」画成「有数据」。
  const gapMs = useMemo(() => {
    if (pts.length < 3) return Number.POSITIVE_INFINITY;
    const deltas: number[] = [];
    for (let i = 1; i < pts.length; i += 1) deltas.push(pts[i].at - pts[i - 1].at);
    deltas.sort((a, b) => a - b);
    const median = deltas[Math.floor(deltas.length / 2)] || 0;
    return Math.max(15 * 60_000, median * 3);
  }, [pts]);

  const segments = useMemo(() => {
    const out: AreaChartPoint[][] = [];
    let current: AreaChartPoint[] = [];
    for (const point of pts) {
      if (current.length > 0 && point.at - current[current.length - 1].at > gapMs) {
        out.push(current);
        current = [];
      }
      current.push(point);
    }
    if (current.length > 0) out.push(current);
    return out;
  }, [pts, gapMs]);

  const xAt = (at: number) => PAD.left + ((at - t0) / (t1 - t0)) * innerW;
  const yAt = (value: number) => PAD.top + innerH - (Math.max(value, 0) / max) * innerH;

  const paths = useMemo(
    () =>
      series.flatMap((item) =>
        segments.map((segment, segIndex) => {
          const line = segment
            .map((point, index) => {
              const x = (PAD.left + ((point.at - t0) / (t1 - t0)) * innerW).toFixed(2);
              const y = (PAD.top + innerH - (Math.max(point.values[item.key] ?? 0, 0) / max) * innerH).toFixed(2);
              return `${index === 0 ? "M" : "L"}${x},${y}`;
            })
            .join(" ");
          const area =
            segment.length > 1
              ? `${line} L${(PAD.left + ((segment[segment.length - 1].at - t0) / (t1 - t0)) * innerW).toFixed(2)},${(
                  PAD.top + innerH
                ).toFixed(2)} L${(PAD.left + ((segment[0].at - t0) / (t1 - t0)) * innerW).toFixed(2)},${(
                  PAD.top + innerH
                ).toFixed(2)} Z`
              : "";
          return { key: `${item.key}-${segIndex}`, base: item.key, tone: item.tone, line, area };
        }),
      ),
    [series, segments, t0, t1, max, innerW, innerH],
  );

  const ticks = useMemo(() => {
    if (gridLines < 1) return [];
    return Array.from({ length: gridLines + 1 }, (_, i) => (max / gridLines) * i);
  }, [gridLines, max]);

  // 时间轴按真实时间均分刻度（空洞会让采样点间距不均，不能按索引取）。
  const timeTicks = useMemo(() => {
    if (pts.length < 2) return [];
    const count = Math.min(5, pts.length);
    return Array.from({ length: count }, (_, i) => t0 + ((t1 - t0) * i) / (count - 1));
  }, [pts.length, t0, t1]);

  const hoverPoint = hover != null ? pts[hover] : undefined;
  const hoverX = hoverPoint ? xAt(hoverPoint.at) : 0;
  const tipX = Math.min(Math.max(hoverX, 72), Math.max(width - 72, 72));

  const handleMove = (event: React.MouseEvent<HTMLDivElement>) => {
    if (pts.length < 2 || innerW <= 0) return;
    const rect = event.currentTarget.getBoundingClientRect();
    const rel = Math.min(Math.max(event.clientX - rect.left - PAD.left, 0), innerW);
    const target = t0 + (rel / innerW) * (t1 - t0);
    // 时间轴不是等距的（有休眠空洞），二分找时间上最近的采样点。
    let lo = 0;
    let hi = pts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (pts[mid].at < target) lo = mid + 1;
      else hi = mid;
    }
    const prev = Math.max(0, lo - 1);
    const index = Math.abs(pts[lo].at - target) <= Math.abs(pts[prev].at - target) ? lo : prev;
    setHover(index);
  };

  return (
    <div
      ref={wrapRef}
      className={cx("chart", className)}
      style={{ height }}
      onMouseMove={handleMove}
      onMouseLeave={() => setHover(null)}
    >
      {width > 0 && pts.length >= 2 ? (
        <>
          <svg className="chart-svg" width={width} height={height} role="img" aria-label={label ?? "流量趋势图"}>
            <defs>
              {series.map((item) => (
                <linearGradient key={item.key} id={`area-${gid}-${item.key}`} x1="0" y1="0" x2="0" y2="1">
                  <stop offset="0%" stopColor={toneFill(item.tone)} stopOpacity="1" />
                  <stop offset="100%" stopColor={toneFill(item.tone)} stopOpacity="0" />
                </linearGradient>
              ))}
            </defs>

            {/* 横向网格 + y 轴刻度 */}
            {ticks.map((tick, index) => {
              const y = yAt(tick);
              return (
                <g key={`grid-${index}`}>
                  <line x1={PAD.left} y1={y} x2={PAD.left + innerW} y2={y} stroke="var(--chart-grid)" strokeWidth="1" />
                  <text x={PAD.left - 8} y={y + 3.5} textAnchor="end" className="chart-axis-text">
                    {(formatAxis ?? formatValue)(tick)}
                  </text>
                </g>
              );
            })}

            {/* 面积 + 折线（按休眠空洞分段，避免跨空洞连线） */}
            {paths.map((item) => (
              <g key={item.key}>
                {item.area && <path d={item.area} fill={`url(#area-${gid}-${item.base})`} stroke="none" />}
                <path
                  d={item.line}
                  fill="none"
                  stroke={toneColor(item.tone)}
                  strokeWidth="1.6"
                  strokeLinejoin="round"
                  strokeLinecap="round"
                />
              </g>
            ))}

            {/* x 轴时间 */}
            {timeTicks.map((at, index) => {
              const anchor = index === 0 ? "start" : index === timeTicks.length - 1 ? "end" : "middle";
              const x = Math.min(Math.max(xAt(at), PAD.left), PAD.left + innerW);
              return (
                <text key={`t-${index}`} x={x} y={height - 6} textAnchor={anchor} className="chart-axis-text">
                  {formatTime(at)}
                </text>
              );
            })}

            {/* 十字线 */}
            {hoverPoint && (
              <g>
                <line
                  x1={hoverX}
                  y1={PAD.top}
                  x2={hoverX}
                  y2={PAD.top + innerH}
                  stroke="var(--chart-cursor)"
                  strokeWidth="1"
                  strokeDasharray="3 3"
                />
                {series.map((item) => (
                  <circle
                    key={`dot-${item.key}`}
                    cx={hoverX}
                    cy={yAt(hoverPoint.values[item.key] ?? 0)}
                    r="3"
                    fill="var(--bg)"
                    stroke={toneColor(item.tone)}
                    strokeWidth="1.6"
                  />
                ))}
              </g>
            )}
          </svg>

          {hoverPoint && (
            <div className="chart-tip" style={{ left: tipX, top: 6 }}>
              <div className="chart-tip-time">{formatTime(hoverPoint.at)}</div>
              {series.map((item) => (
                <div key={`tip-${item.key}`} className="chart-tip-row">
                  <span className="chart-tip-dot" style={{ background: toneColor(item.tone) }} />
                  <span className="chart-tip-label">{item.label}</span>
                  <span className="chart-tip-value">{formatValue(hoverPoint.values[item.key] ?? 0)}</span>
                </div>
              ))}
            </div>
          )}
        </>
      ) : (
        <div className="chart-empty" style={{ height }}>
          {emptyHint}
        </div>
      )}
    </div>
  );
}

/** 图表图例：小圆点 + 名称 + 可选数值。 */
export function ChartLegend({
  series,
  values,
}: {
  series: AreaChartSeries[];
  values?: Record<string, string>;
}) {
  return (
    <div className="chart-legend">
      {series.map((item) => (
        <span key={item.key} className="chart-legend-item">
          <span className="chart-legend-dot" style={{ background: toneColor(item.tone) }} />
          <span className="chart-legend-label">{item.label}</span>
          {values?.[item.key] != null && <span className="chart-legend-value">{values[item.key]}</span>}
        </span>
      ))}
    </div>
  );
}
