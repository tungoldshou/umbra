//! proxyctl CLI 调用与输出解析。
//!
//! 三层职责分开，方便测试：
//! 1. `Cli::run` —— 直接执行原生二进制 `<root>/proxyctl`，只用 **argv 数组**
//!    （绝不过 shell），带超时、`kill_on_drop`，子进程退出码非 0 时把 stderr 包成 AppError。
//! 2. `parse_*` —— 纯函数，输入 CLI 的 JSON（或文本），输出 dto 类型。全部有单测，
//!    因为 CLI 的字段类型会漂（比如 sysproxy.port 是字符串、doctor.problems 是数字），
//!    这些坑必须在解析层一次性吃掉，不能漏到前端。

use crate::dto::{
    AdviseReport, AdviseSuggestion, AiCheckReport, AiConfigSafe, AiNodeCheck, AiServiceStatus,
    AppliedStatus, ApplyResult, AskAction, AskResult, ColdChange, DelayMap, DoctorCheck,
    DoctorReport, ExplainResult, Fixable, LogEntry, LogErrors, LogGroup, Node, NodeList,
    RouteChange, RouteLists, RulesUpdateResult, SwitchResult, SysProxyState, TrafficSample,
    UpdateInfo,
};
use crate::error::{AppError, AppResult};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

// ---------------------------------------------------------------- 子进程

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone)]
pub struct Cli {
    /// 原生可执行文件：`<root>/proxyctl`。
    pub script: PathBuf,
    pub root: PathBuf,
}

impl Cli {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root: PathBuf = root.into();
        let script = root.join("proxyctl");
        Self { script, root }
    }

    /// 跑一条 proxyctl 子命令。`args` 是 argv（不要带引号，绝不拼 shell）。
    pub async fn run(&self, args: &[String], timeout: Duration) -> AppResult<CmdOutput> {
        let mut cmd = tokio::process::Command::new(&self.script);
        cmd.args(args)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // 超时后 drop 掉 child 会 kill 掉进程，避免留下僵尸进程。
            .kill_on_drop(true);

        let fut = cmd.output();
        let out = match tokio::time::timeout(timeout, fut).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                return Err(AppError::io(
                    &format!("启动 {} 失败", self.script.display()),
                    e,
                ))
            }
            Err(_) => {
                return Err(AppError::timeout(
                    &format!("proxyctl {}", args.first().cloned().unwrap_or_default()),
                    timeout.as_secs(),
                ))
            }
        };

        Ok(CmdOutput {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        })
    }

    /// 跑一条 `--json` 子命令并解析。
    ///
    /// 注意：**退出码非 0 也可能有合法 JSON**（比如 `update --check --json` 在发布源
    /// 不可用时打印 `{"ok": false, ...}` 并退出 1），所以先尝试解析，解析不了才报错。
    pub async fn run_json(&self, args: &[String], timeout: Duration) -> AppResult<Value> {
        let out = self.run(args, timeout).await?;
        if let Some(v) = parse_json_loose(&out.stdout) {
            return Ok(v);
        }
        let stderr = out.stderr.trim();
        let stdout = out.stdout.trim();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            "(无输出)"
        };
        Err(AppError::new(
            "cli_failed",
            format!(
                "proxyctl {} 失败（退出码 {}）：{}",
                args.first().cloned().unwrap_or_default(),
                out.code,
                truncate(detail, 400)
            ),
        )
        .hint("确认内核在运行、节点配置没坏；也可以在终端手跑这条命令看完整输出"))
    }

    /// 跑一条输出纯文本的子命令（`log --errors`）。
    pub async fn run_text(&self, args: &[String], timeout: Duration) -> AppResult<String> {
        let out = self.run(args, timeout).await?;
        if out.code != 0 && out.stdout.trim().is_empty() {
            return Err(AppError::new(
                "cli_failed",
                format!(
                    "proxyctl {} 失败（退出码 {}）：{}",
                    args.first().cloned().unwrap_or_default(),
                    out.code,
                    truncate(out.stderr.trim(), 400)
                ),
            ));
        }
        Ok(out.stdout)
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// 宽松解析：整段 → 从第一个 `{`/`[` 开始 → 逐行倒着找。
///
/// 为什么要宽松：CLI 侧的 `out()` 偶尔会先打一行提示（stderr 混进 stdout、
/// 或者 future 的进度条），一刀切 from_str 会整个命令失败。
pub fn parse_json_loose(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    for (i, ch) in trimmed.char_indices() {
        if ch == '{' || ch == '[' {
            if let Ok(v) = serde_json::from_str::<Value>(&trimmed[i..]) {
                return Some(v);
            }
        }
    }
    for line in trimmed.lines().rev() {
        let line = line.trim();
        if line.starts_with('{') || line.starts_with('[') {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                return Some(v);
            }
        }
    }
    None
}

// ---------------------------------------------------------------- 宽松取值

fn as_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn as_opt_str(v: Option<&Value>) -> Option<String> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(other) => Some(as_str(other)),
    }
}

fn as_bool(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => s == "true" || s == "1",
        _ => false,
    }
}

/// 数字或数字字符串都能取（sysproxy.port 在 CLI 里是字符串 "10808"）。
fn as_u64_loose(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64().or_else(|| n.as_i64().map(|i| i.max(0) as u64)),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn as_i64_loose(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_u64().map(|u| u as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn as_f64_loose(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn as_u16_loose(v: Option<&Value>) -> Option<u16> {
    as_u64_loose(v).and_then(|n| u16::try_from(n).ok())
}

fn as_u32_loose(v: Option<&Value>) -> Option<u32> {
    as_u64_loose(v).and_then(|n| u32::try_from(n).ok())
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|x| match x {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                Value::Null => None,
                other => Some(as_str(other)),
            })
            .collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- status

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatusJson {
    pub version: String,
    pub core_version: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub port: u16,
    pub api_port: u16,
    pub active: Option<String>,
    pub active_server: Option<String>,
    pub clash_mode: String,
    pub ai_node: Option<String>,
    pub tun_configured: bool,
    pub tun_ready: bool,
    pub dns_misconfigured: Vec<String>,
    pub ad_block: bool,
    pub sysproxy: BTreeMap<String, SysProxyState>,
    /// 内核实际应用过的配置；内核没在跑时是 None。
    pub applied: Option<AppliedStatus>,
}

/// `core_version` 在 CLI 里是 "sing-box 1.12.12"，前端只要版本号。
pub fn normalize_core_version(raw: &str) -> String {
    let t = raw.trim();
    t.strip_prefix("sing-box ").unwrap_or(t).trim().to_string()
}

pub fn parse_status(v: &Value) -> StatusJson {
    let mut sysproxy = BTreeMap::new();
    if let Some(map) = v.get("sysproxy").and_then(Value::as_object) {
        for (svc, entry) in map {
            // 值是 {enabled, server, port}；port 是字符串。
            let enabled = as_bool(entry.get("enabled"));
            let server = as_opt_str(entry.get("server")).unwrap_or_else(|| "127.0.0.1".into());
            let port = as_u16_loose(entry.get("port")).unwrap_or(0);
            sysproxy.insert(
                svc.clone(),
                SysProxyState {
                    enabled,
                    server,
                    port,
                },
            );
        }
    }
    StatusJson {
        version: as_opt_str(v.get("version")).unwrap_or_default(),
        core_version: normalize_core_version(&as_str(&v["core_version"])),
        running: as_bool(v.get("running")),
        pid: as_u32_loose(v.get("pid")),
        port: as_u16_loose(v.get("port")).unwrap_or(0),
        api_port: as_u16_loose(v.get("api_port")).unwrap_or(0),
        active: as_opt_str(v.get("active")),
        active_server: as_opt_str(v.get("active_server")),
        clash_mode: as_opt_str(v.get("clash_mode")).unwrap_or_else(|| "Rule".into()),
        ai_node: as_opt_str(v.get("ai_node")),
        tun_configured: as_bool(v.get("tun_configured")),
        tun_ready: as_bool(v.get("tun_ready")),
        dns_misconfigured: str_list(v.get("dns_misconfigured")),
        ad_block: as_bool(v.get("ad_block")),
        sysproxy,
        applied: parse_applied_status(v.get("applied")),
    }
}

/// 解析 `status --json` 的 `applied`；`null`/缺失都表示内核没在跑。
///
/// 精确结构以 proxyctl 的 `applied_status()` 为准：
/// `{at, pid, core_version, cold:[{key,label}], drift:[...], baseline}`。
pub fn parse_applied_status(value: Option<&Value>) -> Option<AppliedStatus> {
    let obj = value?.as_object()?;
    Some(AppliedStatus {
        at: as_opt_str(obj.get("at")),
        pid: as_u32_loose(obj.get("pid")),
        core_version: normalize_core_version(
            &as_opt_str(obj.get("core_version")).unwrap_or_default(),
        ),
        cold: parse_cold_list(obj.get("cold")),
        drift: str_list(obj.get("drift")),
        baseline: as_bool(obj.get("baseline")),
    })
}

/// `cold: [{key,label}]`；老输出可能只给 key，label 兜底成 key。
fn parse_cold_list(value: Option<&Value>) -> Vec<ColdChange> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Value::String(key) if !key.is_empty() => Some(ColdChange {
                key: key.clone(),
                label: key.clone(),
            }),
            Value::Object(map) => {
                let key = as_str(map.get("key").unwrap_or(&Value::Null));
                if key.is_empty() {
                    return None;
                }
                let label = as_opt_str(map.get("label")).unwrap_or_else(|| key.clone());
                Some(ColdChange { key, label })
            }
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- list

pub fn parse_list(v: &Value) -> NodeList {
    let nodes = v
        .get("nodes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|n| Node {
                    name: as_str(&n["name"]),
                    kind: as_opt_str(n.get("type")).unwrap_or_else(|| "unknown".into()),
                    server: as_str(&n["server"]),
                    port: as_u16_loose(n.get("port")).unwrap_or(0),
                    // CLI 里 disabled 只有 true 或 null，null 要变 false。
                    disabled: as_bool(n.get("disabled")),
                    up_mbps: as_f64_loose(n.get("up_mbps")),
                    down_mbps: as_f64_loose(n.get("down_mbps")),
                    remark: as_opt_str(n.get("remark")).unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    NodeList {
        active: as_opt_str(v.get("active")),
        nodes,
    }
}

// ---------------------------------------------------------------- stats → 速率

#[derive(Debug, Clone, PartialEq)]
pub struct StatsSample {
    pub at: String,
    pub down: u64,
    pub up: u64,
    pub conns: u32,
    pub node: String,
    pub delay: Option<i64>,
}

pub fn parse_stats(v: &Value) -> Vec<StatsSample> {
    v.get("samples")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|s| StatsSample {
                    at: as_str(&s["at"]),
                    down: as_u64_loose(s.get("down")).unwrap_or(0),
                    up: as_u64_loose(s.get("up")).unwrap_or(0),
                    conns: as_u32_loose(s.get("conns")).unwrap_or(0),
                    node: as_opt_str(s.get("node")).unwrap_or_default(),
                    delay: as_i64_loose(s.get("delay")).filter(|d| *d > 0),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 把「累计字节」的采样差分成「每秒速率」。
///
/// 三个坑：
/// - 第一条没有前一条可比 → 速率记 0（前端画图起点就是 0）。
/// - 内核重启后计数器归零，delta 会变成负数 → 这一条记 0，不要算成巨大负值。
/// - 采样间隔不一定是整 5 分钟（手动 --sample 或漏采），所以按真实时间差算。
pub fn samples_to_traffic(samples: &[StatsSample]) -> Vec<TrafficSample> {
    let mut out = Vec::with_capacity(samples.len());
    let mut prev: Option<(&StatsSample, i64)> = None;
    for s in samples {
        let ts = parse_iso_ts(&s.at);
        let (down_rate, up_rate) = match (prev, ts) {
            (Some((p, pts)), Some(cur)) => {
                let dt = (cur - pts).max(1) as f64;
                let dd = s.down.saturating_sub(p.down) as f64;
                let du = s.up.saturating_sub(p.up) as f64;
                // 计数器回绕/重启：差值为 0 或异常大时按 0 处理（saturating_sub 已吃掉负数）。
                let sane = dt <= 3600.0;
                if sane {
                    (dd / dt, du / dt)
                } else {
                    (0.0, 0.0)
                }
            }
            _ => (0.0, 0.0),
        };
        if let Some(t) = ts {
            prev = Some((s, t));
        }
        out.push(TrafficSample {
            at: s.at.clone(),
            down: s.down,
            up: s.up,
            conns: s.conns,
            node: s.node.clone(),
            delay: s.delay,
            down_rate,
            up_rate,
        });
    }
    out
}

/// 解析 `2026-10-29T01:50:52+08:00` → unix 秒。不引入 chrono，手写足够。
pub fn parse_iso_ts(s: &str) -> Option<i64> {
    let s = s.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> { s.get(from..to)?.parse::<i64>().ok() };
    let y = num(0, 4)?;
    let mo = num(5, 7)?;
    let d = num(8, 10)?;
    let h = num(11, 13)?;
    let mi = num(14, 16)?;
    let se = num(17, 19)?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    // 时区：+08:00 / -05:00 / Z / 无
    let mut offset = 0i64;
    let rest = &s[19..];
    if let Some(zone) = rest.strip_prefix('Z') {
        let _ = zone;
        offset = 0;
    } else if let Some(zone) = rest.strip_prefix(['+', '-']) {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let mut parts = zone.split(':');
        let oh: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let om: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        offset = sign * (oh * 3600 + om * 60);
    }
    let days = days_from_civil(y, mo as u32, d as u32);
    Some(days * 86_400 + h * 3600 + mi * 60 + se - offset)
}

/// Howard Hinnant 的 days_from_civil，1970-01-01 起算。
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------- explain

pub fn parse_explain(v: &Value) -> Vec<ExplainResult> {
    // 真实输出是 {ok, exit, results:[...]}；老版本可能直接给数组，两种都吃。
    let items = v
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| v.as_array().cloned())
        .unwrap_or_default();
    items
        .iter()
        .map(|r| ExplainResult {
            domain: as_str(&r["domain"]),
            matched: as_bool(r.get("matched")),
            rule_index: as_i64_loose(r.get("rule_index")),
            reason: as_opt_str(r.get("reason")).unwrap_or_default(),
            action: as_opt_str(r.get("action")).unwrap_or_default(),
            outbound: as_opt_str(r.get("outbound")).unwrap_or_default(),
            exit: as_opt_str(r.get("exit")).unwrap_or_default(),
            verdict: as_opt_str(r.get("verdict")).unwrap_or_default(),
            dns_server: as_opt_str(r.get("dns_server")).unwrap_or_default(),
            dns_reason: as_opt_str(r.get("dns_reason")).unwrap_or_default(),
            resolved_ips: str_list(r.get("resolved_ips")),
            geoip_hit: as_opt_str(r.get("geoip_hit")).unwrap_or_default(),
        })
        .collect()
}

// ---------------------------------------------------------------- doctor

/// CLI 的 level 里有 "err"，前端类型是 ok|info|warn|error，这里统一。
pub fn normalize_level(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ok" => "ok".into(),
        "info" => "info".into(),
        "warn" | "warning" => "warn".into(),
        "err" | "error" | "fatal" => "error".into(),
        "" => "info".into(),
        other => other.to_string(),
    }
}

pub fn parse_doctor(v: &Value) -> DoctorReport {
    let checks: Vec<DoctorCheck> = v
        .get("checks")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|c| DoctorCheck {
                    level: normalize_level(&as_str(&c["level"])),
                    message: as_str(&c["message"]),
                })
                .collect()
        })
        .unwrap_or_default();

    let fixable: Vec<Fixable> = v
        .get("fixable")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|f| Fixable {
                    kind: as_str(&f["kind"]),
                    desc: as_str(&f["desc"]),
                })
                .collect()
        })
        .unwrap_or_default();

    // CLI 的 problems 是数字计数；前端要的是「问题清单」。
    // 优先从 err/warn 的 check 文案里提，提不到再用计数凑一条，保证条数对得上。
    let declared = as_u64_loose(v.get("problems")).unwrap_or(0);
    let mut problems: Vec<String> = checks
        .iter()
        .filter(|c| c.level == "error" || c.level == "warn")
        .map(|c| c.message.clone())
        .collect();
    if declared as usize > problems.len() {
        problems.push(format!(
            "另有 {} 项问题（详见体检明细）",
            declared as usize - problems.len()
        ));
    }
    let ok = as_bool(v.get("ok")) && declared == 0;

    DoctorReport {
        ok,
        problems,
        fixable,
        checks,
    }
}

// ---------------------------------------------------------------- test / route / switch / update

pub fn parse_test(v: &Value) -> DelayMap {
    let mut map = DelayMap::new();
    if let Some(delays) = v.get("delays").and_then(Value::as_object) {
        for (name, d) in delays {
            map.insert(name.clone(), as_i64_loose(Some(d)).filter(|x| *x > 0));
        }
    }
    map
}

pub fn parse_route(v: &Value) -> RouteLists {
    RouteLists {
        proxy_domains: str_list(v.get("proxy_domains")),
        direct_domains: str_list(v.get("direct_domains")),
        ai_domains: str_list(v.get("ai_domains")),
        direct_processes: str_list(v.get("direct_processes")),
        proxy_processes: str_list(v.get("proxy_processes")),
        apple_cn_direct: v
            .get("apple_cn_direct")
            .map(|x| as_bool(Some(x)))
            .unwrap_or(true),
        ai_group: v.get("ai_group").map(|x| as_bool(Some(x))).unwrap_or(true),
        ai_node: as_opt_str(v.get("ai_node")),
        auto_group: v
            .get("auto_group")
            .map(|x| as_bool(Some(x)))
            .unwrap_or(true),
    }
}

pub fn parse_rules_update(v: &Value) -> RulesUpdateResult {
    RulesUpdateResult {
        ok: as_bool(v.get("ok")),
        updated: str_list(v.get("updated")),
        failed: str_list(v.get("failed")),
        reloaded: as_bool(v.get("reloaded")),
    }
}

pub fn parse_ai_check(v: &Value) -> AiCheckReport {
    let results = v
        .get("results")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|r| {
                    let mut services = BTreeMap::new();
                    if let Some(map) = r.get("services").and_then(Value::as_object) {
                        for (k, sv) in map {
                            services.insert(
                                k.clone(),
                                AiServiceStatus {
                                    label: as_opt_str(sv.get("label")).unwrap_or_else(|| k.clone()),
                                    ok: as_bool(sv.get("ok")),
                                    http_code: as_i64_loose(sv.get("http_code")).unwrap_or(0),
                                    latency_ms: as_i64_loose(sv.get("latency_ms")).unwrap_or(0),
                                    detail: as_opt_str(sv.get("detail")).unwrap_or_default(),
                                },
                            );
                        }
                    }
                    AiNodeCheck {
                        node: as_str(&r["node"]),
                        country: as_opt_str(r.get("country")).unwrap_or_else(|| "?".into()),
                        exit_ip: as_opt_str(r.get("exit_ip")).unwrap_or_default(),
                        trace_ms: as_i64_loose(r.get("trace_ms")).filter(|x| *x >= 0),
                        score: as_u32_loose(r.get("score")).unwrap_or(0),
                        total: as_u32_loose(r.get("total")).unwrap_or(5),
                        services,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    AiCheckReport {
        ok: as_bool(v.get("ok")),
        checked_at: as_opt_str(v.get("checked_at")),
        recommended: as_opt_str(v.get("recommended")),
        bound: as_opt_str(v.get("bound")),
        results,
    }
}

pub fn parse_advise(v: &Value) -> AdviseReport {
    let suggestions = v
        .get("suggestions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|s| AdviseSuggestion {
                    id: as_opt_str(s.get("id")).unwrap_or_default(),
                    domain: as_opt_str(s.get("domain")).unwrap_or_default(),
                    recommended_action: as_opt_str(s.get("recommended_action"))
                        .unwrap_or_else(|| "direct".into()),
                    reason: as_opt_str(s.get("reason")).unwrap_or_default(),
                    confidence: as_opt_str(s.get("confidence")).unwrap_or_else(|| "medium".into()),
                    current_rule: as_opt_str(s.get("current_rule")).unwrap_or_default(),
                    current_chain: as_opt_str(s.get("current_chain")).unwrap_or_default(),
                    count: as_u64_loose(s.get("count")).unwrap_or(0),
                    bytes: as_u64_loose(s.get("bytes")).unwrap_or(0),
                    source: as_opt_str(s.get("source")).unwrap_or_else(|| "heuristic".into()),
                })
                .collect()
        })
        .unwrap_or_default();
    AdviseReport {
        ok: as_bool(v.get("ok")),
        used_llm: as_bool(v.get("used_llm")),
        total_connections: as_u64_loose(v.get("total_connections")).unwrap_or(0),
        final_connections: as_u64_loose(v.get("final_connections")).unwrap_or(0),
        diagnostics: str_list(v.get("diagnostics")),
        suggestions,
        llm_error: as_opt_str(v.get("llm_error")),
    }
}

pub fn parse_ask(v: &Value) -> AskResult {
    let actions = v
        .get("actions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| AskAction {
                    kind: as_opt_str(a.get("type")).unwrap_or_default(),
                    target: as_opt_str(a.get("target")).unwrap_or_default(),
                    label: as_opt_str(a.get("label")).unwrap_or_default(),
                    reason: as_opt_str(a.get("reason")).unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    AskResult {
        ok: as_bool(v.get("ok")),
        answer: as_opt_str(v.get("answer")).unwrap_or_default(),
        actions,
        used_llm: as_bool(v.get("used_llm")),
        llm_error: as_opt_str(v.get("llm_error")),
    }
}

pub fn parse_ai_config(v: &Value) -> AiConfigSafe {
    AiConfigSafe {
        ok: as_bool(v.get("ok")),
        provider: as_opt_str(v.get("provider")).unwrap_or_else(|| "openai".into()),
        endpoint: as_opt_str(v.get("endpoint")).unwrap_or_default(),
        model: as_opt_str(v.get("model")).unwrap_or_default(),
        has_api_key: as_bool(v.get("has_api_key")),
        api_key_masked: as_opt_str(v.get("api_key_masked")).unwrap_or_default(),
        configured: as_bool(v.get("configured")),
    }
}

/// allow/deny/route rm/route clear 的统一出口。
/// `kind` 是 "proxy"|"direct"，`action` 是 "add"|"remove"|"clear"；
/// 输出 action 拼成 "proxy:add" 这种，前端按它决定 toast 文案。
///
/// CLI 新版给 `hot` / `needs_restart` 布尔值；旧版曾把 `applied`/`cold_keys`
/// 数组直接塞进这两个字段，所以这里对非空数组也兜底成 true。
pub fn parse_route_change(v: &Value, kind: &str, action: &str) -> RouteChange {
    let code = as_i64_loose(v.get("code")).unwrap_or(0) as i32;
    let ok_field = match v.get("ok") {
        Some(_) => as_bool(v.get("ok")),
        None => matches!(code, 0 | 3),
    };
    // 退出码 1/4/5 明确是失败，即使旧版 CLI 仍硬编码 ok=true。
    let ok = ok_field && !matches!(code, 1 | 4 | 5);
    RouteChange {
        ok,
        action: format!("{kind}:{action}"),
        changed: str_list(v.get("changed")),
        unchanged: str_list(v.get("unchanged")),
        removed: str_list(v.get("removed")),
        hot: bool_or_nonempty_array(v.get("hot")),
        needs_restart: bool_or_nonempty_array(v.get("needs_restart")),
        hot_tags: str_list(v.get("hot_tags")),
        cold_keys: str_list(v.get("cold_keys")),
        restarted: as_bool(v.get("restarted")),
        detail: as_opt_str(v.get("detail")).unwrap_or_default(),
        code,
    }
}

/// 布尔字段的宽松解析：`true`/`false` 之外，也把旧版 CLI 的非空数组当成 true。
fn bool_or_nonempty_array(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Array(items)) => !items.is_empty(),
        other => as_bool(other),
    }
}

/// `apply --json`。
///
/// 注意 `ok == true && needs_restart == true` 是**正常**结果（退出码 3）：
/// 能热的已经热了，剩下的必须重启。前端不要把它当错误弹红框。
pub fn parse_apply(v: &Value) -> ApplyResult {
    let code = as_i64_loose(v.get("code")).unwrap_or(0) as i32;
    // 退出码 4/5 是失败，即使旧版/异常输出把 ok 写成 true 也不能信。
    let ok = as_bool(v.get("ok")) && !matches!(code, 1 | 4 | 5);
    ApplyResult {
        ok,
        state: as_opt_str(v.get("state")).unwrap_or_default(),
        code,
        written: as_bool(v.get("written")),
        pid: as_i64_loose(v.get("pid")).filter(|p| *p > 0),
        applied: str_list(v.get("applied")),
        hot: as_bool(v.get("hot")),
        needs_restart: as_bool(v.get("needs_restart")),
        cold: parse_cold_list(v.get("cold")),
        cold_keys: str_list(v.get("cold_keys")),
        restarted: as_bool(v.get("restarted")),
        downtime_ms: as_i64_loose(v.get("downtime_ms")).filter(|d| *d >= 0),
        active: as_opt_str(v.get("active")),
        detail: as_opt_str(v.get("detail")).unwrap_or_default(),
    }
}

pub fn parse_switch(v: &Value) -> SwitchResult {
    SwitchResult {
        ok: as_bool(v.get("ok")),
        node: as_str(&v["node"]),
        delay: as_i64_loose(v.get("delay")).filter(|d| *d > 0),
    }
}

/// `update --check --json`：成功 `{ok:true,up_to_date,current,latest[,target]}`，
/// 失败 `{ok:false,error,source}`。失败不抛错 —— 前端只是提示「检查不了」。
pub fn parse_update(v: &Value, current_version: &str) -> UpdateInfo {
    let ok = as_bool(v.get("ok"));
    let current = as_opt_str(v.get("current")).unwrap_or_else(|| current_version.to_string());
    if !ok {
        return UpdateInfo {
            ok: false,
            up_to_date: true,
            current,
            latest: None,
            target: None,
        };
    }
    UpdateInfo {
        ok: true,
        up_to_date: as_bool(v.get("up_to_date")),
        current,
        latest: as_opt_str(v.get("latest")),
        target: as_opt_str(v.get("target")),
    }
}

// ---------------------------------------------------------------- log --errors（文本）

/// 解析 `proxyctl log --errors` 的三段文本。
///
/// 真实格式（缩进有讲究）：
/// ```text
/// 本次运行（上次 up 之后）报错分类
///   220× connection: ...
///        ↳ 解释：...
///
/// 网络切换噪音（内核自愈，可忽略）
///   ...
/// 真实报错 511 条 / 11 类；噪音 3489 条
/// ```
/// 规则：非空且不以空白开头的行 = 组标题；`数字× 内容` = 条目；`↳` = 上一条的解释。
pub fn parse_log_errors(text: &str) -> LogErrors {
    let mut groups: Vec<LogGroup> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if !indented {
            // 汇总行（"真实报错 511 条 / 11 类；噪音 3489 条"）不是分组，跳过。
            if line.contains("真实报错") && line.contains("噪音") {
                continue;
            }
            groups.push(LogGroup {
                title: line.trim().to_string(),
                lines: Vec::new(),
            });
            continue;
        }
        let body = line.trim();
        let Some(group) = groups.last_mut() else {
            // 还没见到标题就有缩进行：兜底开一个组，别丢内容。
            groups.push(LogGroup {
                title: "报错".into(),
                lines: vec![body.to_string()],
            });
            continue;
        };
        if body.starts_with('↳') {
            // 解释行接在上一条后面，前端一行显示。
            let arrow = body.to_string();
            if let Some(last) = group.lines.last_mut() {
                last.push('　');
                last.push_str(&arrow);
            } else {
                group.lines.push(arrow);
            }
        } else {
            group.lines.push(body.to_string());
        }
    }
    LogErrors { groups }
}

// ---------------------------------------------------------------- 日志行

/// 去掉 ANSI 色码（CSI 序列 + OSC 标题）。sing-box 的日志每行都带颜色。
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            // CSI: ESC [ ... 终止字节 0x40..=0x7E
            Some('[') => {
                chars.next();
                for c2 in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c2) {
                        break;
                    }
                }
            }
            // OSC: ESC ] ... BEL 或 ESC \
            Some(']') => {
                chars.next();
                while let Some(c2) = chars.next() {
                    if c2 == '\u{7}' {
                        break;
                    }
                    if c2 == '\u{1b}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            // 其它两字节转义
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// 解析一行内核日志：
/// `+0800 2026-10-29 02:05:09 ERROR [1360090902 1m30s] router: process DNS packet: ...`
pub fn parse_log_line(raw: &str) -> LogEntry {
    let clean = strip_ansi(raw).trim_end().to_string();
    let mut parts = clean.split_whitespace();
    let tz = parts.next().unwrap_or("");
    let looks_tz = tz.len() == 5 && (tz.starts_with('+') || tz.starts_with('-'));
    if looks_tz {
        let _date = parts.next();
        let time = parts.next().unwrap_or("");
        let level = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        let mut message = rest.join(" ");
        // 去掉 [连接ID 时长] 前缀，前端只关心消息本身。
        if message.starts_with('[') {
            if let Some(end) = message.find(']') {
                message = message[end + 1..].trim_start().to_string();
            }
        }
        return LogEntry {
            ts: time.to_string(),
            level: level.to_ascii_uppercase(),
            message,
            raw: clean,
        };
    }
    // 非标准行：`--- proxyctl up 2026-10-29 02:14:14 ---` 或堆栈续行。
    if let Some(rest) = clean.strip_prefix("--- proxyctl up ") {
        let ts = rest.trim_end_matches('-').trim();
        let time = ts.rsplit(' ').next().unwrap_or("").to_string();
        return LogEntry {
            ts: time,
            level: "INFO".into(),
            message: clean.clone(),
            raw: clean,
        };
    }
    LogEntry {
        ts: String::new(),
        level: "INFO".into(),
        message: clean.trim().to_string(),
        raw: clean,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn cli_runs_native_binary_directly_with_argv() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pc-cli-native-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("proxyctl");
        // 假原生 CLI：把收到的 argv 原样打回来，证明没过 shell、没经过解释器。
        std::fs::write(&bin, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt
            .block_on(
                Cli::new(dir.clone())
                    .run(&["status".into(), "--json".into()], Duration::from_secs(5)),
            )
            .unwrap();
        assert_eq!(out.code, 0);
        assert_eq!(
            out.stdout.lines().collect::<Vec<_>>(),
            vec!["status", "--json"]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn cli_missing_binary_reports_io_error() {
        let dir = std::env::temp_dir().join(format!("pc-cli-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(Cli::new(dir.clone()).run(&["status".into()], Duration::from_secs(5)))
            .unwrap_err();
        assert_eq!(err.code, "io");
        assert!(err.message.contains("proxyctl"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn status_normalizes_core_version_and_string_ports() {
        let v = serde_json::json!({
            "version": "0.3.2",
            "core_version": "sing-box 1.12.12",
            "running": true,
            "pid": 65721,
            "port": 10808,
            "api_port": 10813,
            "active": "vps-hy2",
            "active_server": "203.0.113.10",
            "tun_configured": true,
            "tun_ready": true,
            "dns_misconfigured": [],
            "ad_block": false,
            "sysproxy": {"Wi-Fi": {"enabled": false, "server": "127.0.0.1", "port": "10808"}}
        });
        let s = parse_status(&v);
        assert_eq!(s.core_version, "1.12.12");
        assert_eq!(s.pid, Some(65721));
        assert_eq!(s.sysproxy["Wi-Fi"].port, 10808, "port 是字符串也要能取");
        assert!(!s.sysproxy["Wi-Fi"].enabled);
        assert_eq!(s.active.as_deref(), Some("vps-hy2"));
    }

    #[test]
    fn list_maps_null_disabled_to_false() {
        let v = serde_json::json!({
            "active": "a",
            "nodes": [
                {"name": "a", "type": "hysteria2", "server": "1.2.3.4", "port": 20000,
                 "disabled": null, "up_mbps": 75, "down_mbps": null, "remark": ""},
                {"name": "b", "type": "ss", "server": "5.6.7.8", "port": 8388, "disabled": true}
            ]
        });
        let l = parse_list(&v);
        assert_eq!(l.nodes.len(), 2);
        assert!(!l.nodes[0].disabled);
        assert_eq!(l.nodes[0].up_mbps, Some(75.0));
        assert_eq!(l.nodes[0].down_mbps, None);
        assert!(l.nodes[1].disabled);
        assert_eq!(l.nodes[1].port, 8388);
    }

    #[test]
    fn iso_ts_handles_offsets() {
        // 2026-10-29T01:50:52+08:00 == 2026-10-28T17:50:52Z
        assert_eq!(
            parse_iso_ts("2026-10-29T01:50:52+08:00"),
            Some(1_793_209_852)
        );
        assert_eq!(parse_iso_ts("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_ts("bad"), None);
    }

    #[test]
    fn stats_differencing_yields_rates_and_drops_negative() {
        let samples = vec![
            StatsSample {
                at: "2026-10-29T01:50:00+08:00".into(),
                down: 1000,
                up: 100,
                conns: 3,
                node: "a".into(),
                delay: Some(120),
            },
            // 5 分钟后 +6000 字节 → 20 B/s
            StatsSample {
                at: "2026-10-29T01:55:00+08:00".into(),
                down: 7000,
                up: 400,
                conns: 4,
                node: "a".into(),
                delay: Some(130),
            },
            // 内核重启，计数归零 → 速率 0，不能出现负值
            StatsSample {
                at: "2026-10-29T02:00:00+08:00".into(),
                down: 10,
                up: 1,
                conns: 0,
                node: "b".into(),
                delay: None,
            },
        ];
        let t = samples_to_traffic(&samples);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].down_rate, 0.0, "第一条没有前值");
        assert!((t[1].down_rate - 20.0).abs() < 0.001);
        assert!((t[1].up_rate - 1.0).abs() < 0.001);
        assert_eq!(t[2].down_rate, 0.0, "计数器回绕要归零");
        assert!(t.iter().all(|s| s.down_rate >= 0.0 && s.up_rate >= 0.0));
    }

    #[test]
    fn explain_unwraps_results() {
        let v = serde_json::json!({
            "ok": true, "exit": "vps-hy2 (hysteria2 203.0.113.10:20000)",
            "results": [
                {"domain": "github.com", "matched": true, "rule_index": 15,
                 "reason": "rule_set=geosite-gfw", "action": "", "outbound": "proxy",
                 "exit": "x", "verdict": "走代理"}
            ]
        });
        let r = parse_explain(&v);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].domain, "github.com");
        assert_eq!(r[0].rule_index, Some(15));
        assert!(r[0].matched);
    }

    #[test]
    fn doctor_converts_count_to_list_and_normalizes_err() {
        let v = serde_json::json!({
            "ok": false, "problems": 2,
            "fixable": [{"kind": "dns", "desc": "DNS 指错"}],
            "checks": [
                {"level": "ok", "message": "内核在跑"},
                {"level": "err", "message": "TUN 没起"},
                {"level": "warn", "message": "系统代理残留"}
            ]
        });
        let d = parse_doctor(&v);
        assert!(!d.ok);
        assert_eq!(
            d.problems,
            vec!["TUN 没起".to_string(), "系统代理残留".to_string()]
        );
        assert_eq!(d.checks[1].level, "error");
        assert_eq!(d.fixable[0].kind, "dns");
    }

    #[test]
    fn doctor_pads_problems_when_count_exceeds_checks() {
        let v = serde_json::json!({"ok": false, "problems": 3, "checks": [{"level": "err", "message": "x"}]});
        let d = parse_doctor(&v);
        // 明细里只有 1 条，剩下的 2 项合并成一句提示（不是逐条编造文案）
        assert_eq!(d.problems.len(), 2);
        assert!(d.problems[1].contains("另有 2 项"));
    }

    #[test]
    fn update_failure_is_not_an_error() {
        let v = serde_json::json!({"ok": false, "error": "发布源不可用", "source": "https://x"});
        let u = parse_update(&v, "0.3.2");
        assert!(!u.ok);
        assert_eq!(u.current, "0.3.2");
        assert_eq!(u.latest, None);
    }

    #[test]
    fn update_success_maps_target() {
        let v = serde_json::json!({"ok": true, "up_to_date": false, "current": "0.3.1",
                                   "latest": "0.3.2", "target": "0.3.2"});
        let u = parse_update(&v, "0.3.1");
        assert!(u.ok && !u.up_to_date);
        assert_eq!(u.target.as_deref(), Some("0.3.2"));
    }

    #[test]
    fn route_change_labels_kind_and_action() {
        let v = serde_json::json!({"ok": true, "action": "proxy_domains",
                                   "changed": ["a.com"], "unchanged": ["b.com"]});
        let c = parse_route_change(&v, "proxy", "add");
        assert_eq!(c.action, "proxy:add");
        assert_eq!(c.changed, vec!["a.com".to_string()]);
        assert!(c.removed.is_empty());
    }

    #[test]
    fn apply_exit_3_is_not_an_error() {
        // apply 在「热的部分已生效、还有改动要重启」时退出码是 3，
        // stdout 里仍是合法 JSON —— 前端必须看成"部分成功"，不是失败。
        let v: Value = serde_json::from_str(
            r#"{"ok":true,"pid":424,"applied":["pc-proxy-domains"],"hot":true,
                "needs_restart":true,"cold":[{"key":"log","label":"日志级别 / 格式"}],
                "cold_keys":["log"],"restarted":false,"downtime_ms":null,
                "active":"t-hy2","config":"/tmp/config.json","tun":false,
                "detail":"以下改动必须重启内核才生效","dry_run":false}"#,
        )
        .unwrap();
        let r = parse_apply(&v);
        assert!(r.ok);
        assert!(r.needs_restart);
        assert_eq!(r.pid, Some(424));
        assert_eq!(r.applied, vec!["pc-proxy-domains".to_string()]);
        assert_eq!(r.cold.len(), 1);
        assert_eq!(r.cold[0].key, "log");
        assert_eq!(r.cold[0].label, "日志级别 / 格式");
        assert!(!r.restarted);
        assert_eq!(r.downtime_ms, None);
    }

    #[test]
    fn apply_cold_without_label_falls_back_to_key() {
        let v: Value =
            serde_json::from_str(r#"{"ok":true,"cold":[{"key":"inbounds"}],"detail":""}"#).unwrap();
        let r = parse_apply(&v);
        assert_eq!(r.cold[0].label, "inbounds");
        assert!(!r.hot && !r.restarted);
        assert_eq!(r.downtime_ms, None);
    }

    #[test]
    fn ansi_strip_removes_csi_and_osc() {
        let raw = "\u{1b}[31mERROR\u{1b}[0m \u{1b}[38;5;38m123\u{1b}[0m ok\u{1b}]0;title\u{7}";
        assert_eq!(strip_ansi(raw), "ERROR 123 ok");
    }

    #[test]
    fn log_line_parses_singbox_format() {
        let raw = "+0800 2026-10-29 02:05:09 \u{1b}[31mERROR\u{1b}[0m [\u{1b}[38;5;38m1360090902\u{1b}[0m 1m30s] router: process DNS packet: bad rdata";
        let e = parse_log_line(raw);
        assert_eq!(e.ts, "02:05:09");
        assert_eq!(e.level, "ERROR");
        assert_eq!(e.message, "router: process DNS packet: bad rdata");
        assert!(!e.raw.contains('\u{1b}'), "raw 不能带色码");
    }

    #[test]
    fn log_line_handles_start_marker_and_plain_lines() {
        let m = parse_log_line("--- proxyctl up 2026-10-29 02:14:14 ---");
        assert_eq!(m.ts, "02:14:14");
        assert_eq!(m.level, "INFO");
        let p = parse_log_line("    at foo.bar (x.py:1)");
        assert_eq!(p.level, "INFO");
        assert_eq!(p.message, "at foo.bar (x.py:1)");
    }

    #[test]
    fn log_errors_groups_and_skips_summary() {
        let text = "本次运行（上次 up 之后）报错分类\n  220× connection: timeout\n        ↳ 解释：节点挂了\n\n网络切换噪音（内核自愈，可忽略）\n  3489× noise\n\n真实报错 511 条 / 11 类；噪音 3489 条\n";
        let g = parse_log_errors(text);
        assert_eq!(g.groups.len(), 2);
        assert_eq!(g.groups[0].title, "本次运行（上次 up 之后）报错分类");
        assert_eq!(g.groups[0].lines.len(), 1, "↳ 解释要并进上一条");
        assert!(g.groups[0].lines[0].contains("220×"));
        assert!(g.groups[0].lines[0].contains("↳"));
        assert_eq!(g.groups[1].lines, vec!["3489× noise".to_string()]);
    }

    #[test]
    fn json_loose_tolerates_noise() {
        assert!(parse_json_loose("").is_none());
        assert_eq!(parse_json_loose("{\"a\":1}").unwrap()["a"], 1);
        assert_eq!(parse_json_loose("warn: x\n{\"a\":2}").unwrap()["a"], 2);
        assert_eq!(parse_json_loose("noise\n[1,2]").unwrap()[1], 2);
    }
}
