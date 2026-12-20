//! 前后端数据契约（Rust 侧）。
//!
//! 一一对应 macos/src/lib/types.ts。字段名必须逐字一致（全是 snake_case），
//! 改动前先告知 Lead —— 前端 typecheck 依赖这些名字。
//!
//! 两条硬规则：
//! 1. 这里**永远不出现** password / uuid / secret / public_key 之类字段。
//!    节点密码只在 CLI 侧用，Rust 连读都不读（serde 默认忽略未知字段）。
//! 2. 可选字段用 Option<T> 且不加 skip_serializing，序列化成 null —— 前端类型
//!    写的是 `T | null`，缺字段会让 zustand 里的判空逻辑走错分支。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------------------------------------------------------- 助手 / 设置

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperState {
    pub installed: bool,
    pub running: bool,
    pub version: Option<String>,
    pub socket: String,
    pub error: Option<String>,
}

impl Default for HelperState {
    fn default() -> Self {
        Self {
            installed: false,
            running: false,
            version: None,
            socket: crate::helper::SOCKET_PATH.to_string(),
            error: Some("特权助手未安装".into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollSettings {
    pub snapshot: u64,
    pub connections: u64,
    pub logs: u64,
}

impl Default for PollSettings {
    fn default() -> Self {
        // 与 types.ts / mock.ts 的默认值一致：snapshot 3s、connections 2s、logs 500ms。
        Self {
            snapshot: 3,
            connections: 2,
            logs: 500,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub root: Option<String>,
    pub theme: String,
    pub tray_title: bool,
    pub launch_at_login: bool,
    pub reduce_motion: bool,
    pub poll: PollSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            root: None,
            theme: "dark".into(),
            tray_title: true,
            launch_at_login: false,
            reduce_motion: false,
            poll: PollSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bootstrap {
    pub root: String,
    pub version: String,
    pub core_version: String,
    pub helper: HelperState,
    pub settings: Settings,
}

// ---------------------------------------------------------------- 快照

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SysProxyState {
    pub enabled: bool,
    pub server: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub running: bool,
    pub pid: Option<u32>,
    pub port: u16,
    pub api_port: u16,
    pub active: Option<String>,
    pub active_server: Option<String>,
    pub active_type: Option<String>,
    pub clash_mode: String,
    pub ai_node: Option<String>,
    pub tun_enabled: bool,
    pub tun_ready: bool,
    pub tun_iface: Option<String>,
    pub dns: Vec<String>,
    pub dns_misconfigured: Vec<String>,
    pub ad_block: bool,
    pub block_quic: bool,
    pub sysproxy: BTreeMap<String, SysProxyState>,
    pub uptime_sec: Option<u64>,
    pub version: String,
    pub core_version: String,
    pub helper: HelperState,
    /// `status --json` 的 `applied`：内核没在跑时为 null。
    pub applied: Option<AppliedStatus>,
    pub updated_at: f64,
}

/// 内核当前实际应用过的配置快照（`status --json` 的 `applied`）。
///
/// 字段直接对应 CLI 侧 `applied_status()`：`at` / `pid` / `core_version`
/// 来自 applied.json；`cold` 是必须重启才能生效的段；`drift` 是运行中的规则集
/// 与期望内容不一致的项；`baseline == true` 表示还没有应用快照。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppliedStatus {
    pub at: Option<String>,
    pub pid: Option<u32>,
    pub core_version: String,
    pub cold: Vec<ColdChange>,
    pub drift: Vec<String>,
    pub baseline: bool,
}

// ---------------------------------------------------------------- 节点

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub server: String,
    pub port: u16,
    pub disabled: bool,
    pub up_mbps: Option<f64>,
    pub down_mbps: Option<f64>,
    pub remark: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeList {
    pub active: Option<String>,
    pub nodes: Vec<Node>,
}

/// `Record<string, number | null>` —— 测速结果。null = 不通/超时。
pub type DelayMap = BTreeMap<String, Option<i64>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwitchResult {
    pub ok: bool,
    pub node: String,
    pub delay: Option<i64>,
}

// ---------------------------------------------------------------- 流量 / 连接

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Rates {
    pub up: u64,
    pub down: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficSample {
    /// ISO8601 带时区，直接来自 `proxyctl stats --json`。
    pub at: String,
    /// 累计字节（不是速率）——前端画总量用。
    pub down: u64,
    pub up: u64,
    pub conns: u32,
    pub node: String,
    pub delay: Option<i64>,
    /// 由相邻样本差分算出的每秒速率。
    pub down_rate: f64,
    pub up_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub host: String,
    pub destination_ip: String,
    pub destination_port: u16,
    pub network: String,
    pub rule: String,
    pub chains: Vec<String>,
    pub upload: u64,
    pub download: u64,
    pub start: String,
    pub process_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionsPayload {
    pub connections: Vec<Connection>,
    pub download_total: u64,
    pub upload_total: u64,
}

// ---------------------------------------------------------------- 分流 / 诊断

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteLists {
    pub proxy_domains: Vec<String>,
    pub direct_domains: Vec<String>,
    #[serde(default)]
    pub ai_domains: Vec<String>,
    #[serde(default)]
    pub direct_processes: Vec<String>,
    #[serde(default)]
    pub proxy_processes: Vec<String>,
    #[serde(default)]
    pub apple_cn_direct: bool,
    #[serde(default)]
    pub ai_group: bool,
    #[serde(default)]
    pub ai_node: Option<String>,
    #[serde(default)]
    pub auto_group: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteChange {
    pub ok: bool,
    pub action: String,
    pub changed: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
    /// 名单改动是不是**已经热生效**（内核没重启）。老版本 CLI 不带这个字段。
    #[serde(default)]
    pub hot: bool,
    /// 除名单外还有别的改动必须重启才能生效（比如同时改了日志级别）
    #[serde(default)]
    pub needs_restart: bool,
    /// 已经热生效的 tag（`pc-proxy-domains` / `pc-direct-domains` / `active`）
    #[serde(default)]
    pub hot_tags: Vec<String>,
    /// 必须重启才生效的稳定 key（`log` / `dns` / `outbounds` …）
    #[serde(default)]
    pub cold_keys: Vec<String>,
    /// 这次操作里内核有没有真的重启过
    #[serde(default)]
    pub restarted: bool,
    /// CLI 给出的原因/补充说明；成功时通常为空串
    #[serde(default)]
    pub detail: String,
    /// CLI 退出码：0/3 成功，1/4/5 失败
    #[serde(default)]
    pub code: i32,
}

/// `proxyctl apply --json` 里「必须重启才能生效」的一项。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ColdChange {
    /// 稳定的机器可读 key：inbounds / dns / outbounds / route.rules / log / experimental / baseline
    pub key: String,
    /// 给人看的标签，直接上屏
    pub label: String,
}

/// 应用配置的结果（`proxyctl apply --json`）。
///
/// 关键语义：`ok == true && needs_restart == true` 不是失败 —— 能热的部分已经生效，
/// 剩下的必须重启内核，退出码是 3。前端要据此显示「部分生效，待重启」而不是报错。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyResult {
    pub ok: bool,
    /// 结果状态：ok / needs_restart / dry_run / not_running / error /
    /// root / port / rolled_back / failed。老版本 CLI 不带这个字段。
    #[serde(default)]
    pub state: String,
    /// CLI 退出码（0/1/3/4/5）
    #[serde(default)]
    pub code: i32,
    /// 这次有没有把配置写到磁盘
    #[serde(default)]
    pub written: bool,
    /// 内核 pid；内核没在跑时为 None（这时只写好了磁盘配置）
    pub pid: Option<i64>,
    /// 已经热生效的项："pc-proxy-domains" / "pc-direct-domains" / "active"
    pub applied: Vec<String>,
    /// 这次有没有热生效的动作
    pub hot: bool,
    /// 还有改动必须重启内核才生效
    pub needs_restart: bool,
    pub cold: Vec<ColdChange>,
    /// `cold` 的稳定 key 列表（和 `cold[].key` 同序）
    #[serde(default)]
    pub cold_keys: Vec<String>,
    /// 这次真的重启过内核
    pub restarted: bool,
    /// 重启造成的停机毫秒数（没重启则 None）
    pub downtime_ms: Option<i64>,
    /// 内核此刻在用的节点
    pub active: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainResult {
    pub domain: String,
    pub matched: bool,
    pub rule_index: Option<i64>,
    pub reason: String,
    pub action: String,
    pub outbound: String,
    pub exit: String,
    pub verdict: String,
    #[serde(default)]
    pub dns_server: String,
    #[serde(default)]
    pub dns_reason: String,
    #[serde(default)]
    pub resolved_ips: Vec<String>,
    #[serde(default)]
    pub geoip_hit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RulesUpdateResult {
    pub ok: bool,
    pub updated: Vec<String>,
    pub failed: Vec<String>,
    pub reloaded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiServiceStatus {
    pub label: String,
    pub ok: bool,
    pub http_code: i64,
    pub latency_ms: i64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiNodeCheck {
    pub node: String,
    pub country: String,
    pub exit_ip: String,
    pub trace_ms: Option<i64>,
    pub score: u32,
    pub total: u32,
    pub services: BTreeMap<String, AiServiceStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiCheckReport {
    pub ok: bool,
    pub checked_at: Option<String>,
    pub recommended: Option<String>,
    pub bound: Option<String>,
    pub results: Vec<AiNodeCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdviseSuggestion {
    pub id: String,
    pub domain: String,
    pub recommended_action: String,
    pub reason: String,
    pub confidence: String,
    pub current_rule: String,
    pub current_chain: String,
    pub count: u64,
    pub bytes: u64,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdviseReport {
    pub ok: bool,
    pub used_llm: bool,
    pub total_connections: u64,
    pub final_connections: u64,
    pub diagnostics: Vec<String>,
    pub suggestions: Vec<AdviseSuggestion>,
    pub llm_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskAction {
    #[serde(rename = "type")]
    pub kind: String,
    pub target: String,
    pub label: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskResult {
    pub ok: bool,
    pub answer: String,
    pub actions: Vec<AskAction>,
    pub used_llm: bool,
    pub llm_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiConfigSafe {
    pub ok: bool,
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub has_api_key: bool,
    pub api_key_masked: String,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    /// ok | info | warn | error（CLI 里叫 "err"，我们在解析时归一成 "error"）。
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fixable {
    pub kind: String,
    pub desc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    /// CLI 的 `problems` 是**计数**，前端要的是字符串列表（点开能看是哪几条）。
    /// 解析时把 err/warn 级别的 check 文案提出来填这里。
    pub problems: Vec<String>,
    pub fixable: Vec<Fixable>,
    pub checks: Vec<DoctorCheck>,
}

// ---------------------------------------------------------------- 日志

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    /// HH:MM:SS（内核日志只有时间没有日期）。
    pub ts: String,
    pub level: String,
    pub message: String,
    /// 已去掉 ANSI 色码的整行，日志详情里显示。
    pub raw: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogGroup {
    pub title: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogErrors {
    pub groups: Vec<LogGroup>,
}

// ---------------------------------------------------------------- 升级 / 特权

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub ok: bool,
    pub up_to_date: bool,
    pub current: String,
    pub latest: Option<String>,
    pub target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivResult {
    pub ok: bool,
    pub code: i64,
    pub out: String,
    pub err: String,
}

// ---------------------------------------------------------------- 睡眠唤醒

/// 一次唤醒自愈的结果（`power` 事件的负载）。
///
/// 字段来自 `proxyctl wake --json`（`slept` 由 Rust 侧的墙钟跳变算出来），
/// 前端 `types.ts` 里的 `WakeOutcome` 必须逐字对应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WakeOutcome {
    /// 这次睡了多久（秒）。
    pub slept: u64,
    /// 内核有没有被预检重启（只可能来自 CLI `--restart-if-unhealthy`）。
    pub reloaded: bool,
    /// 被丢掉的日志字节数。
    pub trimmed: u64,
    /// 没动内核的原因；有实际动作时为空串。
    pub skipped: String,
    /// 出错信息；正常时为空串。
    pub error: String,
}

impl WakeOutcome {
    /// 解析 `proxyctl wake --json` 的输出。缺字段就按「没做」处理，不报错。
    pub fn from_json(value: &serde_json::Value, slept: u64) -> Self {
        Self {
            slept,
            reloaded: value
                .get("reloaded")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            trimmed: value.get("trimmed").and_then(|v| v.as_u64()).unwrap_or(0),
            skipped: value
                .get("skipped")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            error: String::new(),
        }
    }

    /// 调用失败：保留睡眠时长，把错误原样带给前端。
    pub fn failed(slept: u64, error: impl Into<String>) -> Self {
        Self {
            slept,
            reloaded: false,
            trimmed: 0,
            skipped: String::new(),
            error: error.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults_match_frontend_mock() {
        let s = Settings::default();
        assert_eq!(s.theme, "dark");
        assert!(s.tray_title);
        assert!(!s.launch_at_login);
        assert_eq!(s.poll.snapshot, 3);
        assert_eq!(s.poll.connections, 2);
        assert_eq!(s.poll.logs, 500);
    }

    #[test]
    fn helper_state_serializes_socket_default() {
        let h = HelperState::default();
        let v = serde_json::to_value(&h).unwrap();
        assert_eq!(v["socket"], crate::helper::SOCKET_PATH);
        assert!(v["version"].is_null());
        assert!(v["error"].is_string());
    }

    #[test]
    fn delay_map_null_entries_survive() {
        let mut m = DelayMap::new();
        m.insert("a".into(), Some(120));
        m.insert("b".into(), None);
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["a"], 120);
        assert!(v["b"].is_null());
    }

    #[test]
    fn wake_outcome_takes_what_proxyctl_reports() {
        let v = serde_json::json!({
            "ok": true,
            "core": true,
            "reloaded": true,
            "trimmed": 12_345,
            "skipped": "",
            "slept": 30,
        });
        let w = WakeOutcome::from_json(&v, 30);
        assert_eq!(w.slept, 30);
        assert!(w.reloaded);
        assert_eq!(w.trimmed, 12_345);
        assert!(w.skipped.is_empty());
        assert!(w.error.is_empty());
    }

    #[test]
    fn wake_outcome_tolerates_throttled_and_missing_fields() {
        // 被 20s 节流时 proxyctl 只回 skipped，没有 reloaded/trimmed。
        let v = serde_json::json!({ "ok": true, "skipped": "距上次唤醒重载不足 20s" });
        let w = WakeOutcome::from_json(&v, 5);
        assert!(!w.reloaded);
        assert_eq!(w.trimmed, 0);
        assert_eq!(w.skipped, "距上次唤醒重载不足 20s");

        let failed = WakeOutcome::failed(8, "boom");
        assert!(!failed.reloaded);
        assert_eq!(failed.error, "boom");
        // 序列化字段名必须与 types.ts 的 WakeOutcome 逐字一致。
        let json = serde_json::to_value(&failed).unwrap();
        for key in ["slept", "reloaded", "trimmed", "skipped", "error"] {
            assert!(json.get(key).is_some(), "缺少字段 {key}");
        }
    }
}
