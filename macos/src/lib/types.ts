// 前端 ↔ Rust 的数据契约。Rust 侧字段一律 snake_case，与此处保持一致。

export type ThemeMode = "dark" | "light" | "system";
export type PageId = "overview" | "nodes" | "connections" | "traffic" | "rules" | "logs" | "settings";

export interface HelperState {
  installed: boolean;
  running: boolean;
  version: string | null;
  socket: string;
  error: string | null;
}

export interface PollSettings {
  snapshot: number;
  connections: number;
  logs: number;
}

export interface Settings {
  root: string | null;
  python: string | null;
  theme: ThemeMode;
  tray_title: boolean;
  launch_at_login: boolean;
  reduce_motion: boolean;
  poll: PollSettings;
}

export interface Bootstrap {
  root: string;
  python: string;
  version: string;
  core_version: string;
  helper: HelperState;
  settings: Settings;
}

export interface SysProxyState {
  enabled: boolean;
  server: string;
  port: number;
}

export interface Snapshot {
  running: boolean;
  pid: number | null;
  port: number;
  api_port: number;
  active: string | null;
  active_server: string | null;
  active_type: string | null;
  tun_enabled: boolean;
  tun_ready: boolean;
  tun_iface: string | null;
  dns: string[];
  dns_misconfigured: string[];
  ad_block: boolean;
  block_quic: boolean;
  sysproxy: Record<string, SysProxyState>;
  uptime_sec: number | null;
  version: string;
  core_version: string;
  helper: HelperState;
  updated_at: number;
}

export interface Node {
  name: string;
  type: string;
  server: string;
  port: number;
  disabled: boolean;
  up_mbps: number | null;
  down_mbps: number | null;
  remark: string;
}

export interface NodeList {
  active: string | null;
  nodes: Node[];
}

export interface Rates {
  up: number;
  down: number;
}

export interface TrafficSample {
  at: string;
  down: number;
  up: number;
  conns: number;
  node: string;
  delay: number | null;
  down_rate: number;
  up_rate: number;
}

export interface Connection {
  id: string;
  host: string;
  destination_ip: string;
  destination_port: number;
  network: string;
  rule: string;
  chains: string[];
  upload: number;
  download: number;
  start: string;
  process_path: string | null;
}

export interface ConnectionsPayload {
  connections: Connection[];
  download_total: number;
  upload_total: number;
}

export type DelayMap = Record<string, number | null>;

export interface RouteLists {
  proxy_domains: string[];
  direct_domains: string[];
}

export interface RouteChange {
  ok: boolean;
  action: string;
  changed: string[];
  unchanged: string[];
  removed: string[];
  /** 名单改动已经热生效（内核没重启）；老版本 CLI 不返回这个字段 */
  hot?: boolean;
  /** 同时还有别的改动必须重启才生效 */
  needs_restart?: boolean;
}

export interface ExplainResult {
  domain: string;
  matched: boolean;
  rule_index: number | null;
  reason: string;
  action: string;
  outbound: string;
  exit: string;
  verdict: string;
}

export interface DoctorCheck {
  level: "ok" | "info" | "warn" | "error" | string;
  message: string;
}

export interface Fixable {
  kind: string;
  desc: string;
}

export interface DoctorReport {
  ok: boolean;
  problems: string[];
  fixable: Fixable[];
  checks: DoctorCheck[];
}

export interface LogEntry {
  ts: string;
  level: string;
  message: string;
  raw: string;
}

export interface LogGroup {
  title: string;
  lines: string[];
}

export interface LogErrors {
  groups: LogGroup[];
}

export interface UpdateInfo {
  ok: boolean;
  up_to_date: boolean;
  current: string;
  latest: string | null;
  target: string | null;
}

export interface PrivResult {
  ok: boolean;
  code: number;
  out: string;
  err: string;
}

export interface SwitchResult {
  ok: boolean;
  node: string;
  delay: number | null;
}

/** 「必须重启才能生效」的一项（`proxyctl apply --json` 的 cold[]）。 */
export interface ColdChange {
  /** 稳定 key：inbounds / dns / outbounds / route.rules / log / experimental / baseline */
  key: string;
  /** 直接上屏的中文标签 */
  label: string;
}

/**
 * 应用配置的结果。
 *
 * `ok && needs_restart` 是正常状态（CLI 退出码 3）：能热的已经生效，剩下的要重启，
 * 界面要显示「已热生效 · 还有 N 项待重启」，而不是报错。
 */
export interface ApplyResult {
  ok: boolean;
  pid: number | null;
  /** 已热生效项："pc-proxy-domains" / "pc-direct-domains" / "active" */
  applied: string[];
  hot: boolean;
  needs_restart: boolean;
  cold: ColdChange[];
  restarted: boolean;
  downtime_ms: number | null;
  active: string | null;
  detail: string;
}

export interface AppError {
  code: string;
  message: string;
  hint: string | null;
}

/** 睡眠唤醒自愈结果（Rust `power.rs` 的 `power` 事件负载，对应 dto.rs 的 WakeOutcome）。 */
export interface WakeOutcome {
  /** 这次睡了多久（秒）。 */
  slept: number;
  /** 配置有没有真的热重载（false = 内核没跑 / 配置坏了 / 被节流）。 */
  reloaded: boolean;
  /** 被丢掉的日志字节数。 */
  trimmed: number;
  /** 跳过重载的原因；成功时为空串。 */
  skipped: string;
  /** 出错信息；正常时为空串。 */
  error: string;
}

export type BackendEvent =
  | "traffic"
  | "snapshot"
  | "connections"
  | "logs"
  | "helper"
  | "power";
