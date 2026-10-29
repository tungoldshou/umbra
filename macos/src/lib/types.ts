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

export interface AppError {
  code: string;
  message: string;
  hint: string | null;
}

export type BackendEvent = "traffic" | "snapshot" | "connections" | "logs" | "helper";
