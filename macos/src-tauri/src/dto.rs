//! 前后端数据契约（Rust 侧）。
//!
//! 一一对应 macos/src/lib/types.ts。字段名必须逐字一致（全是 snake_case），
//! 改动前先告知 Lead —— 前端 typecheck 依赖这些名字。
//!
//! 两条硬规则：
//! 1. 这里**永远不出现** password / uuid / secret / public_key 之类字段。
//!    节点密码只在 Python 侧用，Rust 连读都不读（serde 默认忽略未知字段）。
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
    pub python: Option<String>,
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
            python: None,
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
    pub python: String,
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
    pub updated_at: f64,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteChange {
    pub ok: bool,
    pub action: String,
    pub changed: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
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
}
