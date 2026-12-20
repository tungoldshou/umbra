// 浏览器预览（VITE_MOCK=1）与无 Tauri 环境下的假后端。数据取自真实输出并脱敏。
import type {
  AdviseReport,
  AiCheckReport,
  AiConfigSafe,
  AppliedStatus,
  ApplyResult,
  AskResult,
  Bootstrap,
  ColdChange,
  ConnectionsPayload,
  DelayMap,
  DoctorReport,
  ExplainResult,
  HelperState,
  LogEntry,
  LogErrors,
  Node,
  NodeList,
  PageId,
  PrivResult,
  RouteChange,
  RouteLists,
  RulesUpdateResult,
  Settings,
  Snapshot,
  SwitchResult,
  TrafficSample,
  UpdateInfo,
} from "./types";

const helper: HelperState = {
  installed: true,
  running: true,
  version: "0.1.0",
  socket: "/var/run/proxyctl-helper.sock",
  error: null,
};

const settings: Settings = {
  root: "/Users/zc/Projects/proxyctl",
  theme: "dark",
  tray_title: true,
  launch_at_login: false,
  reduce_motion: false,
  poll: { snapshot: 3, connections: 2, logs: 500 },
};

const NODES: Node[] = [
  { name: "vps-hy2", type: "hysteria2", server: "203.0.113.10", port: 20000, disabled: false, up_mbps: 120.5, down_mbps: 480.2, remark: "主力 · 洛杉矶" },
  { name: "vps-reality", type: "vless", server: "45.77.12.8", port: 443, disabled: false, up_mbps: 80.1, down_mbps: 300.4, remark: "备用 · Reality" },
  { name: "reality-de", type: "vless", server: "91.107.224.15", port: 443, disabled: false, up_mbps: 60.2, down_mbps: 210.9, remark: "德国 · 法兰克福" },
  { name: "ssnz63", type: "shadowsocks", server: "203.0.113.63", port: 8388, disabled: true, up_mbps: null, down_mbps: null, remark: "订阅 · 已停用" },
  { name: "ssnz90", type: "shadowsocks", server: "203.0.113.90", port: 8388, disabled: false, up_mbps: 20.4, down_mbps: 55.8, remark: "订阅 · 日本" },
];

const DELAYS: DelayMap = {
  "vps-hy2": 454,
  "vps-reality": 182,
  "reality-de": 236,
  ssnz63: null,
  ssnz90: 96,
};

let active = "vps-hy2";
let aiNode = "vps-hy2";
let clashMode: "Rule" | "Global" | "Direct" = "Rule";
let running = true;

// 应用配置后仍待重启的冷改动：日志级别必须重启内核才能换。
const MOCK_PENDING_COLD: ColdChange[] = [{ key: "log", label: "日志级别 / 格式" }];

// `status --json` 的 applied 快照：内核实际应用过的那份配置。
// 和真实 CLI 一样，内核没跑时 snapshot() 会把它整个置为 null。
let appliedState: AppliedStatus = {
  at: "2026-11-24 16:40:21",
  pid: 65721,
  core_version: "1.12.12",
  cold: MOCK_PENDING_COLD.slice(),
  drift: ["pc-direct-domains"],
  baseline: false,
};

function snapshot(): Snapshot {
  return {
    running,
    pid: running ? 65721 : null,
    port: 10808,
    api_port: 10813,
    active: running ? active : null,
    active_server: running ? "203.0.113.10:20000" : null,
    active_type: running ? "hysteria2" : null,
    clash_mode: clashMode,
    ai_node: aiNode,
    tun_enabled: true,
    tun_ready: running,
    tun_iface: running ? "utun9" : null,
    // 真实形态：DoH 通常是长 URL 且不止一条，系统代理按网络服务逐条列出。
    // 预览数据取短值会让设置页的长值行永远显示正常，掩盖溢出问题。
    dns: running
      ? [
          "https://cloudflare-dns.com/dns-query",
          "https://dns.alidns.com/dns-query",
          "https://doh.pub/dns-query",
        ]
      : ["192.168.1.1"],
    dns_misconfigured: [],
    ad_block: true,
    block_quic: true,
    sysproxy: {
      "Belkin USB-C LAN": { enabled: false, server: "", port: 0 },
      "Thunderbolt Bridge": { enabled: false, server: "", port: 0 },
      "Wi-Fi": { enabled: true, server: "127.0.0.1", port: 10808 },
      "iPhone USB": { enabled: false, server: "", port: 0 },
    },
    uptime_sec: running ? 7_842 : null,
    version: "0.3.4",
    core_version: "1.12.12",
    helper,
    applied: running
      ? {
          ...appliedState,
          cold: appliedState.cold.map((item) => ({ ...item })),
          drift: [...appliedState.drift],
        }
      : null,
    updated_at: Date.now() / 1000,
  };
}

function history(hours: number): TrafficSample[] {
  const step = 5 * 60 * 1000;
  const count = Math.min(288, Math.max(12, Math.round((hours * 60) / 5)));
  const end = Date.now();
  const samples: TrafficSample[] = [];
  let down = 19_800_000_000;
  let up = 3_600_000_000;
  for (let i = count - 1; i >= 0; i--) {
    const t = end - i * step;
    const phase = (i / count) * Math.PI * 2;
    // 演示数据：日常 ~130 KB/s 下行、40 KB/s 上行，偶尔抬升，24h 累计约 12 GB / 3.5 GB
    const burst = i % 43 === 5 ? 11 : 1;
    const downRate = (1.28e5 + Math.sin(phase * 3) * 2.4e4 + Math.random() * 2e4) * burst;
    const upRate = (4.0e4 + Math.cos(phase * 2) * 1.2e4 + Math.random() * 8e3) * (burst > 1 ? 0.35 : 1);
    down += downRate * 300;
    up += upRate * 300;
    samples.push({
      at: new Date(t).toISOString(),
      down,
      up,
      conns: 30 + Math.round(Math.abs(Math.sin(phase)) * 60),
      node: active,
      delay: DELAYS[active] ?? null,
      down_rate: downRate,
      up_rate: upRate,
    });
  }
  return samples;
}

const HOSTS = [
  ["github.com", "140.82.112.4", 443, "rule_set=geosite-gfw => route(proxy)", "vps-hy2"],
  ["api.openai.com", "104.18.33.45", 443, "rule_set=geosite-gfw => route(proxy)", "vps-hy2"],
  ["www.google.com", "142.250.72.36", 443, "rule_set=geosite-gfw => route(proxy)", "vps-hy2"],
  ["dns.alidns.com", "223.5.5.5", 443, "rule_set=geoip-cn => route(direct)", "direct"],
  ["registry.npmmirror.com", "203.107.44.75", 443, "rule_set=geoip-cn => route(direct)", "direct"],
  ["api.github.com", "140.82.112.6", 443, "rule_set=geosite-gfw => route(proxy)", "vps-hy2"],
  ["cdn.jsdelivr.net", "151.101.1.229", 443, "rule_set=geosite-gfw => route(proxy)", "vps-hy2"],
  ["openviking.local", "127.0.0.1", 1933, "process => route(direct)", "direct"],
];

function connections(): ConnectionsPayload {
  const list = HOSTS.map(([host, ip, port, rule, chain], i) => ({
    id: `conn-${i}`,
    host: String(host),
    destination_ip: String(ip),
    destination_port: Number(port),
    network: "tcp",
    rule: String(rule),
    chains: [String(chain), "proxy"],
    upload: 12_000 + i * 8_500,
    download: 240_000 + i * 156_000,
    start: new Date(Date.now() - (i + 1) * 37_000).toISOString(),
    process_path: i === 0 ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" : null,
  }));
  return {
    connections: list,
    download_total: list.reduce((a, c) => a + c.download, 0),
    upload_total: list.reduce((a, c) => a + c.upload, 0),
  };
}

const LEVELS = ["INFO", "INFO", "INFO", "WARN", "ERROR", "DEBUG"];
const MESSAGES = [
  "router: match[1] rule_set=geosite-gfw => route(proxy)",
  "outbound/hysteria2[vps-hy2]: connection to github.com:443",
  "inbound/tun[utun9]: new connection from 172.19.0.1:53124",
  "dns: exchange failed for api.openai.com: context deadline exceeded",
  "router: match[3] rule_set=geoip-cn => route(direct)",
  "outbound/direct: connection to 223.5.5.5:443",
];

function logs(count: number): LogEntry[] {
  const out: LogEntry[] = [];
  const base = Date.now();
  for (let i = count - 1; i >= 0; i--) {
    const level = LEVELS[i % LEVELS.length];
    const d = new Date(base - i * 1300);
    const ts = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}:${String(
      d.getSeconds(),
    ).padStart(2, "0")}`;
    out.push({
      ts,
      level,
      message: MESSAGES[i % MESSAGES.length],
      raw: `${ts} ${level} ${MESSAGES[i % MESSAGES.length]}`,
    });
  }
  return out;
}

function doctor(): DoctorReport {
  return {
    ok: true,
    problems: [],
    fixable: [],
    checks: [
      { level: "ok", message: "内核 sing-box version 1.12.12" },
      { level: "ok", message: "TUN 已接管 utun9，系统 DNS 指向 172.19.0.2" },
      { level: "ok", message: "bootstrap DNS 已加密：https://doh.pub/dns-query" },
      { level: "ok", message: "Clash API 可访问：127.0.0.1:10813" },
      { level: "info", message: "内核未公证，proxyctl 从终端启动不受影响" },
      { level: "ok", message: "广告拦截规则集已加载（geosite:category-ads-all）" },
    ],
  };
}

const listeners = new Map<string, Set<(payload: unknown) => void>>();
let timer: ReturnType<typeof setInterval> | null = null;
let rate = { up: 44_000, down: 152_000 };
let trafficSeeded = false;

function emit(event: string, payload: unknown) {
  listeners.get(event)?.forEach((cb) => cb(payload));
}

function startTicker() {
  if (timer) return;
  timer = setInterval(() => {
    rate = {
      up: Math.max(20_000, rate.up * (0.92 + Math.random() * 0.16)),
      down: Math.max(80_000, rate.down * (0.9 + Math.random() * 0.2)),
    };
    emit("traffic", { up: Math.round(rate.up), down: Math.round(rate.down) });
    emit("snapshot", snapshot());
  }, 1000);
}

/** 截图/设计走查用：`?theme=light|dark` 覆盖 mock 里的主题设置（真机不受影响）。 */
function themeOverride(): "light" | "dark" | null {
  if (typeof window === "undefined") return null;
  const raw = new URLSearchParams(window.location.search).get("theme");
  return raw === "light" || raw === "dark" ? raw : null;
}

export async function bootstrap(): Promise<Bootstrap> {
  startTicker();
  const theme = themeOverride() ?? settings.theme;
  return {
    root: settings.root!,
    version: "0.3.4",
    core_version: "1.12.12",
    helper,
    settings: { ...settings, theme },
  };
}

export async function getSnapshot(): Promise<Snapshot> {
  startTicker();
  return snapshot();
}

export async function listNodes(): Promise<NodeList> {
  return { active, nodes: NODES.map((n) => ({ ...n })) };
}

export async function switchNode(name: string, group?: "proxy" | "ai"): Promise<SwitchResult> {
  if (group === "ai") {
    aiNode = name;
  } else {
    active = name;
  }
  return { ok: true, node: name, delay: DELAYS[name] ?? null };
}

export async function setMode(mode: "Rule" | "Global" | "Direct"): Promise<string> {
  clashMode = mode;
  emit("snapshot", snapshot());
  return mode;
}

export async function closeConnection(_id: string): Promise<void> {
  void _id;
  return;
}

export async function testNodes(names?: string[]): Promise<DelayMap> {
  const target = names?.length ? names : NODES.map((n) => n.name);
  const out: DelayMap = {};
  for (const n of target) out[n] = DELAYS[n] ?? null;
  return out;
}

export async function getConnections(): Promise<ConnectionsPayload> {
  return connections();
}

export async function trafficHistory(hours: number): Promise<TrafficSample[]> {
  return history(hours);
}

// 路由表：mock 下也持久化，保证增删清空在演示中自洽。
const ROUTE: Required<RouteLists> = {
  proxy_domains: ["googleapis.cn", "gstatic.com"],
  direct_domains: ["opencode.ai", "z.ai", "openviking.local"],
  ai_domains: ["openai.com", "chatgpt.com", "claude.ai", "anthropic.com", "gemini.google.com", "cursor.sh"],
  direct_processes: ["WeChat"],
  proxy_processes: [],
  apple_cn_direct: true,
  ai_group: true,
  ai_node: "vps-hy2",
  auto_group: true,
};

export async function getRoute(): Promise<RouteLists> {
  return {
    ...ROUTE,
    proxy_domains: [...ROUTE.proxy_domains],
    direct_domains: [...ROUTE.direct_domains],
    ai_domains: [...ROUTE.ai_domains],
    direct_processes: [...ROUTE.direct_processes],
    proxy_processes: [...ROUTE.proxy_processes],
    ai_node: aiNode,
  };
}

/**
 * 应用配置（mock）：模拟真实语义 —— 名单改动算「热生效」，日志级别这类算「待重启」。
 * 内核没跑时只写盘（pid=null），绝不冒充「配置已是最新」；设计稿里能看到
 * 热生效 / 待重启 / 未运行三种态，才不会把「部分生效」画成失败。
 */
export async function applyConfig(): Promise<ApplyResult> {
  if (!running) {
    appliedState = { ...appliedState, pid: null, cold: [] };
    return {
      ok: true,
      state: "ok",
      code: 0,
      written: true,
      pid: null,
      applied: [],
      hot: false,
      needs_restart: false,
      cold: [],
      cold_keys: [],
      restarted: false,
      downtime_ms: null,
      active: null,
      detail: "内核没在跑，配置已写好（proxyctl up 后生效）",
    };
  }
  const pending = appliedState.cold.slice();
  appliedState = {
    ...appliedState,
    at: new Date().toISOString().replace("T", " ").slice(0, 19),
    pid: 65721,
    cold: pending.slice(),
    // 真 apply 会把运行时规则集补齐，漂移随之消失。
    drift: [],
  };
  if (pending.length > 0) {
    return {
      ok: true,
      state: "needs_restart",
      code: 3,
      written: true,
      pid: 65721,
      applied: ["pc-proxy-domains"],
      hot: true,
      needs_restart: true,
      cold: pending,
      cold_keys: pending.map((item) => item.key),
      restarted: false,
      downtime_ms: null,
      active,
      detail: "以下改动必须重启内核才生效",
    };
  }
  return {
    ok: true,
    state: "ok",
    code: 0,
    written: true,
    pid: 65721,
    applied: [],
    hot: false,
    needs_restart: false,
    cold: [],
    cold_keys: [],
    restarted: false,
    downtime_ms: null,
    active,
    detail: "配置已是最新",
  };
}

export async function setRoute(
  kind: "proxy" | "direct" | "ai",
  action: "add" | "remove" | "clear",
  domains: string[],
): Promise<RouteChange> {
  const key = kind === "proxy" ? "proxy_domains" : kind === "direct" ? "direct_domains" : "ai_domains";
  const list = ROUTE[key];
  const tags = [kind === "proxy" ? "pc-proxy-domains" : kind === "direct" ? "pc-direct-domains" : "pc-ai-domains"];
  if (action === "clear") {
    const removed = [...list];
    list.length = 0;
    appliedState = { ...appliedState, drift: [] };
    return {
      ok: true,
      action: `${kind}:clear`,
      changed: [],
      unchanged: [],
      removed,
      hot: removed.length > 0,
      needs_restart: false,
      hot_tags: removed.length > 0 ? tags : [],
      cold_keys: [],
      restarted: false,
      detail: removed.length > 0 ? "" : "分流名单本就为空",
      code: 0,
    };
  }
  const changed: string[] = [];
  const unchanged: string[] = [];
  for (const domain of domains) {
    const exists = list.includes(domain);
    if (action === "add") {
      if (exists) unchanged.push(domain);
      else {
        list.push(domain);
        changed.push(domain);
      }
    } else {
      if (!exists) unchanged.push(domain);
      else {
        list.splice(list.indexOf(domain), 1);
        changed.push(domain);
      }
    }
  }
  if (changed.length > 0) {
    appliedState = { ...appliedState, drift: appliedState.drift.filter((item) => !tags.includes(item)) };
  }
  return {
    ok: true,
    action: `${kind}:${action}`,
    changed,
    unchanged,
    removed: action === "remove" ? changed : [],
    hot: changed.length > 0,
    needs_restart: false,
    hot_tags: changed.length > 0 ? tags : [],
    cold_keys: [],
    restarted: false,
    detail: "",
    code: 0,
  };
}

export async function setProcessRoute(
  kind: "proxy" | "direct",
  action: "add" | "remove" | "clear",
  names: string[],
): Promise<RouteChange> {
  const list = kind === "proxy" ? ROUTE.proxy_processes : ROUTE.direct_processes;
  const tag = kind === "proxy" ? "pc-proxy-processes" : "pc-direct-processes";
  if (action === "clear") {
    const removed = [...list];
    list.length = 0;
    return {
      ok: true, action: `${kind}:clear`, changed: [], unchanged: [], removed,
      hot: removed.length > 0, needs_restart: false, hot_tags: removed.length > 0 ? [tag] : [],
      cold_keys: [], restarted: false, detail: "", code: 0,
    };
  }
  const changed: string[] = [];
  for (const name of names) {
    if (action === "add" && !list.includes(name)) {
      list.push(name);
      changed.push(name);
    } else if (action === "remove" && list.includes(name)) {
      list.splice(list.indexOf(name), 1);
      changed.push(name);
    }
  }
  return {
    ok: true, action: `${kind}:${action}`, changed, unchanged: [], removed: action === "remove" ? changed : [],
    hot: changed.length > 0, needs_restart: false, hot_tags: changed.length > 0 ? [tag] : [],
    cold_keys: [], restarted: false, detail: "", code: 0,
  };
}

export async function rulesUpdate(): Promise<RulesUpdateResult> {
  return { ok: true, updated: ["geosite-gfw", "geosite-cn", "geoip-cn", "geosite-category-ads-all"], failed: [], reloaded: true };
}

export async function checkAi(_opts?: { nodes?: string[]; cached?: boolean; autoBind?: boolean }): Promise<AiCheckReport> {
  void _opts;
  return {
    ok: true,
    checked_at: new Date().toISOString(),
    recommended: "vps-hy2",
    bound: null,
    results: NODES.filter((n) => !n.disabled).map((n, i) => ({
      node: n.name,
      country: i === 0 ? "US" : i === 1 ? "US" : "JP",
      exit_ip: n.server,
      trace_ms: DELAYS[n.name] ?? 240,
      score: i === 0 ? 5 : 4,
      total: 5,
      services: {
        openai: { label: "OpenAI", ok: true, http_code: 401, latency_ms: 210, detail: "可用" },
        claude: { label: "Claude", ok: i === 0, http_code: i === 0 ? 401 : 403, latency_ms: 260, detail: i === 0 ? "可用" : "403 拒绝" },
        gemini: { label: "Gemini", ok: true, http_code: 403, latency_ms: 190, detail: "可用" },
        cursor: { label: "Cursor", ok: true, http_code: 200, latency_ms: 220, detail: "可用" },
        copilot: { label: "Copilot", ok: true, http_code: 200, latency_ms: 180, detail: "可用" },
      },
    })),
  };
}

export async function advise(_useLlm = false): Promise<AdviseReport> {
  void _useLlm;
  return {
    ok: true,
    used_llm: false,
    total_connections: 42,
    final_connections: 14,
    diagnostics: ["14/42 条连接落入默认 final，建议把高频国内/CDN 域名显式加入直连。"],
    suggestions: [
      {
        id: "direct:lhhyt.com",
        domain: "lhhyt.com",
        recommended_action: "direct",
        reason: "目标 IP 位于国内（命中 geoip-cn），加入直连可避免 DNS 绕美解析（省 400ms+）",
        confidence: "high",
        current_rule: "geoip-cn",
        current_chain: "direct",
        count: 6,
        bytes: 128_000,
        source: "heuristic",
      },
      {
        id: "ai:t3.codes",
        domain: "t3.codes",
        recommended_action: "ai",
        reason: "海外 AI 服务建议归入独立 AI 策略组，绑定纯净节点防止风控",
        confidence: "high",
        current_rule: "final",
        current_chain: "vps-hy2",
        count: 5,
        bytes: 84_000,
        source: "heuristic",
      },
    ],
    llm_error: null,
  };
}

const mockAiCfg: AiConfigSafe = {
  ok: true,
  provider: "openai",
  endpoint: "https://api.openai.com/v1",
  model: "gpt-4o-mini",
  has_api_key: false,
  api_key_masked: "",
  configured: false,
};

export async function aiConfigGet(): Promise<AiConfigSafe> {
  return { ...mockAiCfg };
}

export async function aiConfigSave(patch: {
  provider?: string;
  endpoint?: string;
  model?: string;
  apiKey?: string;
}): Promise<AiConfigSafe> {
  if (patch.provider) mockAiCfg.provider = patch.provider;
  if (patch.endpoint != null) mockAiCfg.endpoint = patch.endpoint;
  if (patch.model != null) mockAiCfg.model = patch.model;
  if (patch.apiKey != null) {
    mockAiCfg.has_api_key = patch.apiKey.length > 0;
    mockAiCfg.api_key_masked = patch.apiKey ? `${patch.apiKey.slice(0, 4)}...${patch.apiKey.slice(-4)}` : "";
  }
  mockAiCfg.configured = mockAiCfg.has_api_key || mockAiCfg.provider === "ollama";
  return { ...mockAiCfg };
}

export async function askAi(question: string): Promise<AskResult> {
  return {
    ok: true,
    answer: `已分析问题「${question}」：\n- 当前内核运行中，主出口 \`${active}\`，分流模式 \`${clashMode}\`。\n- 可一键执行下方推荐动作（热生效，无需重启内核）。`,
    actions: [
      { type: "deny", target: "lhhyt.com", label: "将 lhhyt.com 加入直连", reason: "避免 DNS 绕美解析" },
      { type: "switch_ai", target: "vps-hy2", label: "AI 分组绑定到 vps-hy2", reason: "OpenAI / Claude 全解锁" },
    ],
    used_llm: false,
    llm_error: null,
  };
}

export async function explain(domain: string): Promise<ExplainResult[]> {
  const isAi = domain.includes("openai") || domain.includes("claude");
  const proxied = !domain.endsWith(".cn");
  return [
    {
      domain,
      matched: true,
      rule_index: isAi ? 15 : proxied ? 18 : 21,
      reason: isAi ? "rule_set=pc-ai-domains" : proxied ? "rule_set=geosite-gfw" : "rule_set=geosite-cn",
      action: "",
      outbound: isAi ? "ai" : proxied ? "proxy" : "direct",
      exit: isAi ? `ai → ${aiNode}` : proxied ? "vps-hy2 (hysteria2 203.0.113.10:20000)" : "本机直连",
      verdict: isAi ? `AI 分组 → ${aiNode}` : proxied ? "走代理 → vps-hy2" : "直连（不走代理）",
      dns_server: proxied ? "remote" : "direct",
      dns_reason: isAi ? "rule_set=pc-ai-domains" : proxied ? "rule_set=geosite-gfw" : "rule_set=geosite-cn",
      resolved_ips: proxied ? ["162.159.140.245"] : ["223.5.5.5"],
      geoip_hit: "",
    },
  ];
}

export async function runDoctor(): Promise<DoctorReport> {
  return doctor();
}

export async function doctorFix(): Promise<PrivResult> {
  return { ok: true, code: 0, out: "已修复 0 项", err: "" };
}

export async function getLogs(count: number): Promise<LogEntry[]> {
  startTicker();
  return logs(count);
}

export async function getLogErrors(): Promise<LogErrors> {
  return {
    groups: [
      { title: "本次运行报错", lines: ["dns: exchange failed for api.openai.com: context deadline exceeded"] },
      { title: "网络切换噪音（内核自愈，可忽略）", lines: ["outbound/hysteria2: connection reset by peer"] },
      { title: "会话级 sniff 噪音", lines: ["sniff: failed to sniff protocol for 172.19.0.1:53124"] },
    ],
  };
}

export async function openLogFolder(): Promise<void> {
  return;
}

export async function checkUpdate(): Promise<UpdateInfo> {
  return { ok: true, up_to_date: true, current: "0.3.4", latest: "0.3.4", target: null };
}

export async function helperStatus(): Promise<HelperState> {
  return helper;
}

export async function helperInstall(): Promise<PrivResult> {
  return { ok: true, code: 0, out: "特权助手已安装", err: "" };
}

export async function helperUninstall(): Promise<PrivResult> {
  return { ok: true, code: 0, out: "特权助手已卸载", err: "" };
}

export async function privileged(action: string, args: string[] = []): Promise<PrivResult> {
  if (action === "down") {
    running = false;
    appliedState = { ...appliedState, pid: null };
  }
  if (action === "up") {
    running = true;
    appliedState = { ...appliedState, pid: 65721 };
  }
  if (action === "restart") {
    // 真重启会重新应用配置并刷新 applied 基线，待重启的冷改动随之清空。
    running = true;
    appliedState = {
      ...appliedState,
      at: new Date().toISOString().replace("T", " ").slice(0, 19),
      pid: 65721,
      core_version: "1.12.12",
      cold: [],
      baseline: false,
    };
  }
  if (action === "enable" || action === "disable") {
    const target = NODES.find((node) => node.name === args[0]);
    if (!target) {
      return { ok: false, code: 2, out: "", err: `节点不存在：${args[0] ?? "?"}` };
    }
    target.disabled = action === "disable";
    if (target.disabled) {
      target.up_mbps = null;
      target.down_mbps = null;
      DELAYS[target.name] = null;
    }
    return { ok: true, code: 0, out: `${action} ${target.name} ok`, err: "" };
  }
  const suffix = args.length > 0 ? ` ${args.join(" ")}` : "";
  return { ok: true, code: 0, out: `${action}${suffix} ok`, err: "" };
}

export async function getSettings(): Promise<Settings> {
  return settings;
}

export async function saveSettings(patch: Partial<Settings>): Promise<Settings> {
  Object.assign(settings, patch);
  return settings;
}

/** 浏览器预览里没有第二个窗口，就把"打开主窗口"退化成当前窗口跳页。 */
export async function openMainWindow(page?: PageId): Promise<void> {
  if (page && window.location.hash !== `#/${page}`) window.location.hash = `#/${page}`;
}

export async function quit(): Promise<void> {
  return;
}

/** 首屏「近 60 秒」曲线：注册第一个 traffic 监听时补一段假历史，避免截图只有 1–2 个点。 */
function seedTrafficHistory() {
  if (trafficSeeded) return;
  trafficSeeded = true;
  const seeds: Array<{ up: number; down: number }> = [];
  for (let i = 0; i < 59; i++) {
    rate = {
      up: Math.max(6_000, rate.up * (0.9 + Math.random() * 0.22)),
      down: Math.max(18_000, rate.down * (0.92 + Math.random() * 0.18)),
    };
    seeds.push({ up: Math.round(rate.up), down: Math.round(rate.down) });
  }
  // 每个点单独取值再异步发出：循环里直接引用 rate 会让 59 条都变成同一个数。
  for (const seed of seeds) setTimeout(() => emit("traffic", seed), 0);
}

export async function on(event: string, cb: (payload: unknown) => void): Promise<() => void> {
  startTicker();
  if (event === "traffic") seedTrafficHistory();
  if (!listeners.has(event)) listeners.set(event, new Set());
  listeners.get(event)!.add(cb);
  if (event === "logs") {
    const id = setInterval(() => {
      // 与 logs() 一致使用本地时间，避免 tail 行与历史行时区错位。
      const l = logs(1)[0];
      emit("logs", [l]);
    }, 1600);
    return () => {
      clearInterval(id);
      listeners.get(event)?.delete(cb);
    };
  }
  return () => listeners.get(event)?.delete(cb);
}
