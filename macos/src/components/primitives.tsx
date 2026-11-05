// 通用原语 v0.4（近单色）：只拼装 ui.css 的语义 class，不写死颜色/尺寸。
// 页面里凡是「卡片 / 指标条 / 胶囊 / 空态 / 页头」都从这里取，保证视觉一致。
import { type ButtonHTMLAttributes, type ReactNode } from "react";
import type { LucideIcon } from "lucide-react";
import { AlertTriangle, ArrowDown, ArrowUp, RotateCw } from "lucide-react";
import { cx, delayTone, formatRateParts } from "@/lib/format";
import type { DelayTone } from "@/lib/format";

/* ------------------------------------------------------------------ 卡片 */

interface CardProps {
  title?: ReactNode;
  subtitle?: ReactNode;
  action?: ReactNode;
  children?: ReactNode;
  className?: string;
  bodyClassName?: string;
  /** 无 header 时的紧凑内边距 */
  tight?: boolean;
  /** @deprecated 极光描边已移除，保留 prop 仅为兼容；等价于强一档描边 */
  lit?: boolean;
  /** hover 反馈（可点击卡片） */
  interactive?: boolean;
}

export function Card({ title, subtitle, action, children, className, bodyClassName, tight, lit, interactive }: CardProps) {
  const hasHead = title != null || subtitle != null || action != null;
  return (
    <section className={cx("card", lit && "card-lit", interactive && "card-interactive", className)}>
      {hasHead && (
        <div className="card-hd">
          <div className="card-hd-main">
            {title != null && <div className="card-title">{title}</div>}
            {subtitle != null && <div className="card-sub">{subtitle}</div>}
          </div>
          {action != null && <div className="card-hd-action">{action}</div>}
        </div>
      )}
      <div className={cx(tight ? "card-tight" : "card-body", bodyClassName)}>{children}</div>
    </section>
  );
}

/* ------------------------------------------------------------ 指标条 */

/** 指标条容器：单卡多格，格子之间只有发丝线。 */
export function StatStrip({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cx("stat-strip", className)}>{children}</div>;
}

interface StatProps {
  label: ReactNode;
  value: ReactNode;
  unit?: string;
  foot?: ReactNode;
  className?: string;
}

/** 指标条里的一格：小标签 + 等宽数值 + 可选脚注。 */
export function Stat({ label, value, unit, foot, className }: StatProps) {
  return (
    <div className={cx("stat", className)}>
      <span className="stat-label">{label}</span>
      <span className="stat-value">
        {value}
        {unit && <span className="stat-unit">{unit}</span>}
      </span>
      {foot != null && <span className="stat-foot">{foot}</span>}
    </div>
  );
}

/* ------------------------------------------------------------------ 指标 */

/** @deprecated 新页面请用 StatStrip + Stat；这里保留无卡片样式兜底。 */
interface MetricProps {
  label: string;
  value: ReactNode;
  unit?: string;
  icon?: LucideIcon;
  foot?: ReactNode;
  className?: string;
}

export function Metric({ label, value, unit, icon: Icon, foot, className }: MetricProps) {
  return (
    <div className={cx("metric-card", className)}>
      <div className="metric-top">
        {Icon && <Icon aria-hidden="true" />}
        <span className="metric-label">{label}</span>
      </div>
      <div className="metric-value">
        {value}
        {unit && <span className="metric-unit">{unit}</span>}
      </div>
      {foot != null && <div className="metric-foot">{foot}</div>}
    </div>
  );
}

/* -------------------------------------------------------------- 状态圆点 */

export type StatusTone = "ok" | "warn" | "danger" | "accent" | "muted";
export type OrbState = "online" | "offline" | "error" | "connecting";

/** 6px 状态圆点：静态，不带光晕/呼吸动画。 */
export function StatusDot({ tone = "muted", size = "md" }: { tone?: StatusTone; size?: "sm" | "md" }) {
  return (
    <span
      className="dot"
      data-tone={tone === "muted" ? undefined : tone}
      style={size === "sm" ? { width: 5, height: 5 } : undefined}
      aria-hidden="true"
    />
  );
}

/** @deprecated 发光球已废弃，等价于 StatusDot。 */
export function StateOrb({ state = "online" }: { state?: OrbState; size?: "sm" | "md" | "lg" }) {
  const tone: StatusTone =
    state === "online" ? "ok" : state === "connecting" ? "accent" : state === "error" ? "danger" : "muted";
  return <StatusDot tone={tone} />;
}

/* ---------------------------------------------------------------- 速率 */

interface RateNumberProps {
  value: number;
  direction: "up" | "down";
  label?: string;
  size?: "sm" | "md" | "lg";
  icon?: boolean;
}

/** 单个方向的速率：↑/↓ + 数值 + 单位（等宽数字，避免跳动）。 */
export function RateNumber({ value, direction, label, size = "md", icon = true }: RateNumberProps) {
  const parts = formatRateParts(value);
  const Icon = direction === "up" ? ArrowUp : ArrowDown;
  return (
    <div className="rate-item">
      <div className="rate-head" data-dir={direction}>
        {icon && <Icon aria-hidden="true" />}
        <span>{label ?? (direction === "up" ? "上行" : "下行")}</span>
      </div>
      <div className="rate-value">
        <span className={cx("rate", size === "sm" && "rate-sm", size === "lg" && "rate-lg")}>{parts.value}</span>
        <span className="rate-unit">{parts.unit}/s</span>
      </div>
    </div>
  );
}

/* -------------------------------------------------------------- 延迟标签 */

interface DelayPillProps {
  delay: number | null | undefined;
  /** 测速进行中 */
  pending?: boolean;
  /** 后缀单位，默认 ms */
  unit?: string;
  /** 悬停提示 */
  title?: string;
}

export function DelayPill({ delay, pending, unit = "ms", title }: DelayPillProps) {
  if (pending) {
    return (
      <span className="delay" data-tone="muted" title={title}>
        <span className="delay-unit">测速中</span>
      </span>
    );
  }
  if (delay == null) {
    return (
      <span className="delay" data-tone="muted" title={title}>
        —
      </span>
    );
  }
  return (
    <span className="delay" data-tone={delayTone(delay)} title={title}>
      {delay}
      <span className="delay-unit">{unit}</span>
    </span>
  );
}

/** 延迟色调对应的中文说明，用于 title 提示。 */
export function delayToneLabel(tone: DelayTone): string {
  switch (tone) {
    case "ok":
      return "极佳";
    case "good":
      return "良好";
    case "warn":
      return "一般";
    case "danger":
      return "较慢";
    default:
      return "未知";
  }
}

/* ------------------------------------------------------------- Sparkline */

interface SparklineProps {
  data: number[];
  width?: number;
  height?: number;
  /** 线条取色：down 用图表下行色，up 用上行色，accent 用品牌色 */
  tone?: "down" | "up" | "accent";
  fill?: boolean;
  className?: string;
}

export function Sparkline({ data, width = 132, height = 34, tone = "down", fill = false, className }: SparklineProps) {
  const values = data.length > 1 ? data : [0, 0];
  /*
   * 34px 高的迷你曲线只画线、不画面积：面积从 0 起填会把整个框涂成实心色带，
   * 从 min 起填又会让 ±10% 的小波动被放大成「心跳异常」。领域取 min/max 各留
   * 20% 余量，形状信息就够用了；数据完全水平时画中线。
   */
  const max = Math.max(...values);
  const min = Math.min(...values);
  const flat = max - min <= Math.max(max, 1) * 0.002;
  const pad = flat ? Math.max(max, 1) * 0.5 : (max - min) * 0.2;
  const hi = max + pad;
  const lo = Math.max(0, min - pad);
  const range = hi - lo || 1;
  const stepX = width / Math.max(values.length - 1, 1);
  const y = (v: number) => height - ((Math.max(v, 0) - lo) / range) * (height - 2) - 1;
  const line = values.map((v, i) => `${i === 0 ? "M" : "L"}${(i * stepX).toFixed(2)},${y(v).toFixed(2)}`).join(" ");
  const area = `${line} L${width},${height} L0,${height} Z`;
  const stroke = tone === "up" ? "var(--chart-up)" : tone === "accent" ? "var(--accent)" : "var(--chart-down)";
  const fillColor =
    tone === "up" ? "var(--chart-fill-up)" : tone === "accent" ? "var(--accent-softer)" : "var(--chart-fill-down)";

  return (
    <svg
      className={cx("sparkline", className)}
      viewBox={`0 0 ${width} ${height}`}
      preserveAspectRatio="none"
      aria-hidden="true"
    >
      {/* 完全水平的数据不画面积，否则是一条能当矩形看的实心色带 */}
      {fill && !flat && <path d={area} fill={fillColor} />}
      <path
        d={line}
        fill="none"
        stroke={stroke}
        strokeWidth="1.25"
        strokeLinejoin="round"
        strokeLinecap="round"
        vectorEffect="non-scaling-stroke"
      />
    </svg>
  );
}

/* ---------------------------------------------------------------- 开关 */

interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  /** 无障碍名称（视觉上由外部 label 提供） */
  label: string;
  tone?: "accent" | "ok";
  className?: string;
}

export function Switch({ checked, onChange, disabled, label, tone, className }: SwitchProps) {
  return (
    <input
      type="checkbox"
      role="switch"
      className={cx("switch", className)}
      aria-label={label}
      checked={checked}
      disabled={disabled}
      data-tone={tone === "ok" ? "ok" : undefined}
      onChange={(event) => onChange(event.target.checked)}
    />
  );
}

/* -------------------------------------------------------------- 页头 */

interface PageHeaderProps {
  /** @deprecated 已移除英文 eyebrow 小标（去装饰化）；传了也不渲染 */
  eyebrow?: string;
  title: string;
  desc?: ReactNode;
  actions?: ReactNode;
}

/** 紧凑页头：标题与说明同一行，右侧动作。 */
export function PageHeader({ title, desc, actions }: PageHeaderProps) {
  return (
    <header className="page-header">
      <div className="page-header-main">
        <h1 className="page-title">{title}</h1>
        {desc && <p className="page-desc">{desc}</p>}
      </div>
      {actions && <div className="page-actions">{actions}</div>}
    </header>
  );
}

/* ------------------------------------------------------------- 工具条 */

export function Toolbar({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cx("toolbar", className)}>{children}</div>;
}

export function ToolbarSpacer() {
  return <span className="toolbar-spacer" />;
}

/* ------------------------------------------------------------- 分段控件 */

interface SegmentedProps<T extends string | number> {
  value: T;
  options: Array<{ value: T; label: ReactNode }>;
  onChange: (value: T) => void;
  size?: "md" | "sm";
  ariaLabel?: string;
}

export function Segmented<T extends string | number>({ value, options, onChange, size = "md", ariaLabel }: SegmentedProps<T>) {
  return (
    <div className={cx("segmented", size === "sm" && "segmented-sm")} role="group" aria-label={ariaLabel}>
      {options.map((option) => (
        <button
          key={String(option.value)}
          type="button"
          data-active={option.value === value ? "true" : undefined}
          aria-pressed={option.value === value}
          onClick={() => onChange(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

/* ------------------------------------------------------------- 状态条 */

/** 行内「图标 + 标签 + 值」，无胶囊底色；用于状态摘要行。 */
export function StatusChip({
  icon: Icon,
  label,
  value,
  tone = "idle",
  title,
}: {
  icon: LucideIcon;
  label: string;
  value: ReactNode;
  tone?: "ok" | "warn" | "off" | "idle";
  title?: string;
}) {
  return (
    <span className="status-chip" data-tone={tone === "idle" ? undefined : tone} title={title}>
      <Icon aria-hidden="true" />
      <span>{label}</span>
      <b>{value}</b>
    </span>
  );
}

/* ---------------------------------------------------------------- 空态 */

interface EmptyStateProps {
  icon?: LucideIcon;
  title: string;
  description?: ReactNode;
  action?: ReactNode;
  className?: string;
}

export function EmptyState({ icon: Icon, title, description, action, className }: EmptyStateProps) {
  return (
    <div className={cx("empty", className)}>
      {Icon && <Icon aria-hidden="true" className="empty-icon" />}
      <div className="empty-title">{title}</div>
      {description && <div className="empty-desc">{description}</div>}
      {action && <div className="empty-action">{action}</div>}
    </div>
  );
}

interface ErrorStateProps {
  message: string;
  onRetry?: () => void;
  className?: string;
}

export function ErrorState({ message, onRetry, className }: ErrorStateProps) {
  return (
    <EmptyState
      className={className}
      icon={AlertTriangle}
      title="数据加载失败"
      description={message}
      action={
        onRetry && (
          <button type="button" className="btn btn-sm" onClick={onRetry}>
            <RotateCw aria-hidden="true" />
            重试
          </button>
        )
      }
    />
  );
}

/** 骨架屏：数据首屏加载时的占位，保持布局不跳。 */
export function Skeleton({ rows = 3, className }: { rows?: number; className?: string }) {
  return (
    <div className={cx("skeleton", className)} aria-hidden="true">
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="skeleton-row" style={{ width: `${100 - i * 12}%` }} />
      ))}
    </div>
  );
}

/* ---------------------------------------------------------------- 键值 */

export function Kv({ k, v, title }: { k: ReactNode; v: ReactNode; title?: string }) {
  return (
    <dl className="kv" title={title}>
      <dt className="kv-k">{k}</dt>
      <dd className="kv-v">{v}</dd>
    </dl>
  );
}

/* ---------------------------------------------------------------- 进度 */

export function Progress({ value, max = 1, className }: { value: number; max?: number; className?: string }) {
  const pct = max <= 0 ? 0 : Math.min(100, Math.max(0, (value / max) * 100));
  return (
    <div className={cx("progress", className)} role="progressbar" aria-valuenow={Math.round(pct)} aria-valuemin={0} aria-valuemax={100}>
      <i style={{ width: `${pct}%` }} />
    </div>
  );
}

/* ------------------------------------------------------------ 图标按钮 */

interface IconButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  icon: LucideIcon;
  label: string;
  active?: boolean;
  variant?: "ghost" | "plain";
}

export function IconButton({ icon: Icon, label, active, variant = "ghost", className, ...rest }: IconButtonProps) {
  return (
    <button
      type="button"
      className={cx("btn btn-icon", variant === "ghost" && "btn-ghost", className)}
      aria-label={label}
      title={label}
      data-active={active ? "true" : undefined}
      {...rest}
    >
      <Icon aria-hidden="true" />
    </button>
  );
}

/* ------------------------------------------------------------ 分组标题 */

export function SectionHead({ title, hint, action }: { title: ReactNode; hint?: ReactNode; action?: ReactNode }) {
  return (
    <div className="section-hd">
      <span className="section-title">{title}</span>
      {hint != null && <span className="section-hint">{hint}</span>}
      {action != null && <span className="section-action">{action}</span>}
    </div>
  );
}
