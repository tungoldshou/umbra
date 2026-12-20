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
  theme: ThemeMode;
  tray_title: boolean;
  launch_at_login: boolean;
  reduce_motion: boolean;
  poll: PollSettings;
}

export interface Bootstrap {
  root: string;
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

/**
 * 内核实际应用过的配置快照（`status --json` 的 `applied`）。
 * 内核没在跑时整个字段是 null。
 */
export interface AppliedStatus {
  at: string | null;
  pid: number | null;
  core_version: string;
  /** 必须重启才能生效的段 */
  cold: ColdChange[];
  /** 运行中的规则集与期望内容不一致的项 */
  drift: string[];
  /** 还没有应用快照，需要重启一次建立基线 */
  baseline: boolean;
}

export interface Snapshot {
  running: boolean;
  pid: number | null;
  port: number;
  api_port: number;
  active: string | null;
  active_server: string | null;
  active_type: string | null;
  clash_mode?: string;
  ai_node?: string | null;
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
  /** 内核实际应用过的配置；内核没在跑时为 null */
  applied?: AppliedStatus | null;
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
  ai_domains?: string[];
  direct_processes?: string[];
  proxy_processes?: string[];
  apple_cn_direct?: boolean;
  ai_group?: boolean;
  ai_node?: string | null;
  auto_group?: boolean;
}

export interface RouteChange {
  ok: boolean;
  action: string;
  changed: string[];
  unchanged: string[];
  removed: string[];
  /** 名单改动已经热生效（内核没重启） */
  hot: boolean;
  /** 同时还有别的改动必须重启才生效 */
  needs_restart: boolean;
  /** 已经热生效的 tag：pc-proxy-domains / pc-direct-domains / active */
  hot_tags: string[];
  /** 必须重启才生效的稳定 key：log / dns / outbounds … */
  cold_keys: string[];
  /** 这次操作里内核有没有真的重启过 */
  restarted: boolean;
  /** 失败原因或补充说明；成功时通常为空串 */
  detail: string;
  /** CLI 退出码：0/3 成功，1/4/5 失败 */
  code: number;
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
  dns_server?: string;
  dns_reason?: string;
  resolved_ips?: string[];
  geoip_hit?: string;
}

export interface RulesUpdateResult {
  ok: boolean;
  updated: string[];
  failed: string[];
  reloaded: boolean;
}

export interface AiServiceStatus {
  label: string;
  ok: boolean;
  http_code: number;
  latency_ms: number;
  detail: string;
}

export interface AiNodeCheck {
  node: string;
  country: string;
  exit_ip: string;
  trace_ms: number | null;
  score: number;
  total: number;
  services: Record<string, AiServiceStatus>;
}

export interface AiCheckReport {
  ok: boolean;
  checked_at: string | null;
  recommended: string | null;
  bound: string | null;
  results: AiNodeCheck[];
}

export interface AdviseSuggestion {
  id: string;
  domain: string;
  recommended_action: "direct" | "proxy" | "ai" | string;
  reason: string;
  confidence: string;
  current_rule: string;
  current_chain: string;
  count: number;
  bytes: number;
  source: string;
}

export interface AdviseReport {
  ok: boolean;
  used_llm: boolean;
  total_connections: number;
  final_connections: number;
  diagnostics: string[];
  suggestions: AdviseSuggestion[];
  llm_error: string | null;
}

export interface AskAction {
  type: string;
  target: string;
  label: string;
  reason: string;
}

export interface AskResult {
  ok: boolean;
  answer: string;
  actions: AskAction[];
  used_llm: boolean;
  llm_error: string | null;
}

export interface AiConfigSafe {
  ok: boolean;
  provider: string;
  endpoint: string;
  model: string;
  has_api_key: boolean;
  api_key_masked: string;
  configured: boolean;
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
  /** ok / needs_restart / dry_run / not_running / error / root / port / rolled_back / failed */
  state: string;
  /** CLI 退出码（0/1/3/4/5） */
  code: number;
  /** 这次有没有把配置写到磁盘 */
  written: boolean;
  pid: number | null;
  /** 已热生效项："pc-proxy-domains" / "pc-direct-domains" / "active" */
  applied: string[];
  hot: boolean;
  needs_restart: boolean;
  cold: ColdChange[];
  /** cold 的稳定 key 列表 */
  cold_keys: string[];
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
  /** 内核有没有被预检重启（只可能来自 CLI `--restart-if-unhealthy`）。 */
  reloaded: boolean;
  /** 被丢掉的日志字节数。 */
  trimmed: number;
  /** 没动内核的原因；有实际动作时为空串。 */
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
