//! Umbra 自动守护（原看门狗）：0 人为自愈，平时静默，全挂才告警。
//!
//! * 内核未运行 → 非 TUN 直接 `up`；TUN 优先走特权助手（免密），再退 `sudo -n up --tun`；
//! * 非 TUN 模式下系统代理被关闭 → 自动重新打开；TUN 下 DNS 未指向 TUN → 自动纠回；
//! * 当前节点快速复核 3 轮全部失败才判定故障，避免网络抖动误切；
//! * 尊重用户手动切换的偏好（写入 `runtime/autopilot.json`）；自动故障切换离开偏好后，
//!   后续巡检发现偏好节点恢复健康即切回；
//! * 故障切换时优先非 backup 的 hy2，再非 backup，最后 backup；切后真实流量验证，全挂切回原节点；
//! * 自动切换有冷却时间防来回横跳；检测到期订阅 → 本地自动更新（成功不弹通知）。

use umbra_core::clash;
use umbra_core::config::{truthy, value_to_i64, value_to_string};
use umbra_core::io_utils::{run_cmd, secure_write, FileLock};
use umbra_core::Paths;
use umbra_sys::helperd::{HelperClient, DEFAULT_SOCKET_PATH};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CURL: &str = "/usr/bin/curl";
const OSASCRIPT: &str = "/usr/bin/osascript";
const HEALTH_TARGETS: [&str; 2] = [
    "https://www.gstatic.com/generate_204",
    "https://www.google.com/generate_204",
];
const LOG_KEEP_LINES: usize = 400;
const SWITCH_COOLDOWN_SECS: u64 = 120;
const CONFIRM_FAIL_ROUNDS: usize = 3;

#[derive(Debug, Clone, Default)]
pub struct WatchdogArgs {
    pub dry_run: bool,
    pub quiet: bool,
}

/// 看门狗回调：接收 argv 与超时秒数，返回 (rc, 合并输出)。
pub type UpdateRunner<'a> = &'a dyn Fn(&[String], u64) -> (i32, String);

// --------------------------------------------------------------------------- 日志与通知

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn log(paths: &Paths, msg: &str, quiet: bool) {
    let line = format!(
        "{}  {msg}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    let runtime = paths.runtime_dir();
    let _ = fs::create_dir_all(&runtime);
    let log_path = runtime.join("watchdog.log");
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
    // 只保留最近 400 行
    if let Ok(text) = fs::read_to_string(&log_path) {
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() > LOG_KEEP_LINES {
            let keep = format!("{}\n", lines[lines.len() - LOG_KEEP_LINES..].join("\n"));
            let _ = fs::write(&log_path, keep);
        }
    }
    if !quiet {
        println!("{line}");
    }
}

/// AppleScript 字符串字面量转义：节点名来自 nodes.json/订阅，可能是任意文本。
fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// macOS 系统通知；失败静默忽略（--quiet 只静音 stdout，不静音通知）。
pub fn notify(title: &str, message: &str) {
    let script = format!(
        "display notification \"{}\" with title \"{}\" sound name \"Ping\"",
        escape_applescript(message),
        escape_applescript(title)
    );
    let _ = run_cmd(&[OSASCRIPT.to_string(), "-e".to_string(), script], 10);
}

// --------------------------------------------------------------------------- 基础探测

fn parse_port_value(v: &Value) -> Option<u16> {
    let n = match v {
        Value::Number(num) => num
            .as_i64()
            .or_else(|| num.as_u64().map(|u| u as i64))
            .or_else(|| num.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        _ => None,
    }?;
    if (0..=u16::MAX as i64).contains(&n) {
        Some(n as u16)
    } else {
        None
    }
}

/// 代理端口：overrides.json（up --port 写的）优先，其次 nodes.json，最后 10808。
pub fn mixed_port(paths: &Paths) -> u16 {
    let mut port_val: Option<Value> = None;
    if let Ok(text) = fs::read_to_string(paths.runtime_dir().join("overrides.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(p) = v.get("mixed_port") {
                if truthy(Some(p)) {
                    port_val = Some(p.clone());
                }
            }
        }
    }
    if port_val.is_none() {
        if let Ok(text) = fs::read_to_string(paths.nodes_json()) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(p) = v
                    .get("client")
                    .and_then(|c| c.get("mixed_port"))
                    .filter(|p| truthy(Some(p)))
                {
                    port_val = Some(p.clone());
                }
            }
        }
    }
    match port_val {
        Some(v) => parse_port_value(&v).unwrap_or(10808),
        None => 10808,
    }
}

/// 节点名（缺失时为空串，避免 panic）。
pub fn node_name(n: &Value) -> String {
    n.get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// 读取 nodes.json，过滤 disabled 节点。
pub fn load_nodes(paths: &Paths) -> (Option<String>, Vec<Value>) {
    match fs::read_to_string(paths.nodes_json()) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(d) => {
                let active = d
                    .get("active")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string());
                let nodes = d
                    .get("nodes")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter(|n| n.is_object() && !truthy(n.get("disabled")))
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                (active, nodes)
            }
            Err(e) => {
                log(paths, &format!("读取 nodes.json 失败：{e}"), false);
                (None, Vec::new())
            }
        },
        Err(e) => {
            log(paths, &format!("读取 nodes.json 失败：{e}"), false);
            (None, Vec::new())
        }
    }
}

/// nodes.json 里 client.tun.enabled 是否为真。
pub fn tun_enabled(paths: &Paths) -> bool {
    fs::read_to_string(paths.nodes_json())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|d| {
            d.get("client")
                .and_then(|c| c.get("tun"))
                .and_then(|t| t.get("enabled"))
                .map(|v| truthy(Some(v)))
        })
        .unwrap_or(false)
}

/// 内核是否在运行：`umbra status` 返回 0 且输出含「内核运行中」。
pub fn core_running(paths: &Paths) -> bool {
    let cli = paths.cli_bin().to_string_lossy().to_string();
    let (rc, out) = run_cmd(&[cli, "status".to_string()], 20);
    rc == 0 && out.contains("内核运行中")
}

/// 经本机混合端口打探测地址；任一成功即认为当前节点可用。
pub fn health(paths: &Paths) -> (bool, String) {
    health_with(paths, 2, 8)
}

pub fn health_with(paths: &Paths, attempts: u32, timeout_secs: u64) -> (bool, String) {
    let proxy = format!("http://127.0.0.1:{}", mixed_port(paths));
    for target in HEALTH_TARGETS {
        for _ in 0..attempts {
            let argv = vec![
                CURL.to_string(),
                "-s".to_string(),
                "-o".to_string(),
                "/dev/null".to_string(),
                "-m".to_string(),
                timeout_secs.to_string(),
                "-x".to_string(),
                proxy.clone(),
                "-w".to_string(),
                "%{http_code}".to_string(),
                target.to_string(),
            ];
            let (rc, out) = run_cmd(&argv, timeout_secs + 4);
            if rc == 0 {
                let code = out.trim();
                if code == "204" || code == "200" {
                    return (true, target.to_string());
                }
            }
        }
    }
    (false, String::new())
}

/// 热切换节点（不测速）。
pub fn switch(paths: &Paths, name: &str) -> (bool, String) {
    let cli = paths.cli_bin().to_string_lossy().to_string();
    let (rc, out) = run_cmd(
        &[
            cli,
            "switch".to_string(),
            name.to_string(),
            "--no-test".to_string(),
        ],
        30,
    );
    (rc == 0, truncate_chars(out.trim(), 200))
}

/// 系统代理是否全部关闭；命令失败返回 None。
pub fn sysproxy_offline(paths: &Paths) -> Option<bool> {
    let cli = paths.cli_bin().to_string_lossy().to_string();
    let (rc, out) = run_cmd(&[cli, "sysproxy".to_string(), "state".to_string()], 20);
    if rc != 0 {
        return None;
    }
    let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    Some(!lines.is_empty() && lines.iter().all(|l| l.contains("关闭")))
}

// --------------------------------------------------------------------------- 订阅

fn num_or(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(v) if truthy(Some(v)) => match v {
            Value::Number(n) => n.as_f64().unwrap_or(default),
            Value::String(s) => s.trim().parse::<f64>().unwrap_or(default),
            Value::Bool(b) => {
                if *b {
                    1.0
                } else {
                    default
                }
            }
            _ => default,
        },
        _ => default,
    }
}

/// 返回到了更新间隔的订阅名（按当前时间）。
pub fn subs_due(paths: &Paths) -> Vec<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    subs_due_at(paths, now)
}

/// 按指定 unix 时间戳判定到期订阅（测试/复用）。
pub fn subs_due_at(paths: &Paths, now_secs: f64) -> Vec<String> {
    let Ok(text) = fs::read_to_string(paths.subs_json()) else {
        return Vec::new();
    };
    let Ok(d) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(arr) = d.get("subscriptions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut due = Vec::new();
    for s in arr {
        let Some(name) = s.get("name").and_then(Value::as_str) else {
            continue;
        };
        let hours = num_or(s.get("interval_hours"), 24.0);
        let last_update = num_or(s.get("last_update"), 0.0);
        if now_secs - last_update >= hours * 3600.0 {
            due.push(name.to_string());
        }
    }
    due
}

/// 订阅到期就调用 `paths.cli_bin() sub update --all --quiet` 拉一次。
pub fn update_due_subs(paths: &Paths, quiet: bool) -> i32 {
    update_due_subs_with(paths, quiet, None)
}

/// 带可选回调的版本，便于测试不执行真实 CLI。
pub fn update_due_subs_with(paths: &Paths, quiet: bool, runner: Option<UpdateRunner<'_>>) -> i32 {
    let names = subs_due(paths);
    if names.is_empty() {
        log(paths, "订阅：没有到期的", true);
        return 0;
    }
    log(
        paths,
        &format!("订阅到期：{} → 自动更新", names.join("、")),
        false,
    );
    let argv = vec![
        paths.cli_bin().to_string_lossy().to_string(),
        "sub".to_string(),
        "update".to_string(),
        "--all".to_string(),
        "--quiet".to_string(),
    ];
    let (rc, out) = match runner {
        Some(f) => f(&argv, 900),
        None => run_cmd(&argv, 900),
    };
    let trimmed = out.trim();
    let tail_lines: Vec<&str> = trimmed.lines().rev().take(5).collect();
    let tail = tail_lines.into_iter().rev().collect::<Vec<_>>().join("\n");
    log(
        paths,
        &format!("  订阅 {} 更新结束 rc={rc}\n{tail}", names.join("、")),
        quiet || rc != 0,
    );
    if rc != 0 {
        notify("订阅自动更新失败", "有订阅更新失败，将下轮重试");
    }
    0
}

// --------------------------------------------------------------------------- 节点测速与候选选择

/// 通过 `umbra test <name> --json` 单测指定节点延迟，不切换当前出口。
pub fn probe_node_delay(paths: &Paths, name: &str) -> Option<i64> {
    let cli = paths.cli_bin().to_string_lossy().to_string();
    let (rc, out) = run_cmd(
        &[
            cli,
            "test".to_string(),
            name.to_string(),
            "--json".to_string(),
        ],
        20,
    );
    if rc != 0 {
        return None;
    }
    let body = out.trim().lines().last().unwrap_or("");
    let data: Value = serde_json::from_str(body).ok()?;
    let d = data.get("delays")?.get(name)?;
    match value_to_i64(d) {
        Some(n) if n > 0 => Some(n),
        _ => None,
    }
}

/// 候选节点顺序：排除当前节点，非 backup 主力优先，backup 应急节点在后。
pub fn candidate_nodes(active: Option<&str>, nodes: &[Value]) -> Vec<Value> {
    let others: Vec<&Value> = nodes
        .iter()
        .filter(|n| match active {
            Some(a) => node_name(n) != a,
            None => true,
        })
        .collect();
    let primaries = others
        .iter()
        .filter(|n| !truthy(n.get("backup")))
        .map(|n| (*n).clone());
    let backups = others
        .iter()
        .filter(|n| truthy(n.get("backup")))
        .map(|n| (*n).clone());
    primaries.chain(backups).collect()
}

/// 按探测延迟对候选排序：仍保持主力优先于 backup，同组内延迟升序，未知延迟排后。
pub fn order_candidates_by_delay(
    active: Option<&str>,
    nodes: &[Value],
    delays: &HashMap<String, Option<i64>>,
) -> Vec<Value> {
    let mut list = candidate_nodes(active, nodes);
    list.sort_by_key(|n| {
        let name = node_name(n);
        let is_backup = if truthy(n.get("backup")) { 1u8 } else { 0u8 };
        let delay = delays.get(&name).and_then(|d| *d).unwrap_or(i64::MAX);
        (is_backup, delay)
    });
    list
}

fn node_desc(n: &Value) -> String {
    let t = n.get("type").and_then(Value::as_str).unwrap_or("?");
    let s = n.get("server").and_then(Value::as_str).unwrap_or("?");
    let p = n
        .get("port")
        .map(value_to_string)
        .unwrap_or_else(|| "?".to_string());
    format!("{t} {s}:{p}")
}

fn sleep_secs(secs: u64) {
    std::thread::sleep(Duration::from_secs(secs));
}

fn sleep_millis(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

// --------------------------------------------------------------------------- 自动驾驶状态（偏好 / 冷却）

#[derive(Debug, Clone, Default)]
pub struct AutopilotState {
    pub preferred: Option<String>,
    pub last_switch_ts: f64,
    /// 自动故障切换离开偏好节点后置位；切回成功、回到偏好或手动切换后清除。
    pub pending_switch_back: bool,
}

fn state_path(paths: &Paths) -> std::path::PathBuf {
    paths.runtime_dir().join("autopilot.json")
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn load_state(paths: &Paths) -> AutopilotState {
    let Ok(text) = fs::read_to_string(state_path(paths)) else {
        return AutopilotState::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return AutopilotState::default();
    };
    AutopilotState {
        preferred: v
            .get("preferred")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        last_switch_ts: v.get("last_switch_ts").and_then(Value::as_f64).unwrap_or(0.0),
        pending_switch_back: v
            .get("pending_switch_back")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

pub fn save_state(paths: &Paths, st: &AutopilotState) {
    let v = json!({
        "preferred": st.preferred,
        "last_switch_ts": st.last_switch_ts,
        "pending_switch_back": st.pending_switch_back,
    });
    if let Ok(bytes) = serde_json::to_vec(&v) {
        let _ = secure_write(&state_path(paths), &bytes);
    }
}

/// 手动 `umbra switch` 后记录偏好，清掉自动切换时间戳与待切回标记，避免看门狗把节点切回旧偏好。
pub fn record_manual_preference(paths: &Paths, node: &str) {
    let mut st = load_state(paths);
    st.preferred = Some(node.to_string());
    st.last_switch_ts = 0.0;
    st.pending_switch_back = false;
    save_state(paths, &st);
}

fn in_cooldown(st: &AutopilotState, now: f64) -> bool {
    st.last_switch_ts > 0.0 && now - st.last_switch_ts < SWITCH_COOLDOWN_SECS as f64
}

/// 自动切换后的状态记账：保留原偏好；若当前节点不是偏好节点则置待切回标记。
fn mark_auto_switch(
    st: &mut AutopilotState,
    pref_before: Option<String>,
    current: Option<&str>,
    now: f64,
) {
    st.preferred = pref_before;
    st.last_switch_ts = now;
    st.pending_switch_back = st.preferred.is_some() && st.preferred.as_deref() != current;
}

/// 当前节点健康时的状态处理结果（便于单测真实时间逻辑）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum HealthyAction {
    Noop,
    LearnedPreferred(String),
    ClearedPending,
    KeptBackup,
    SkippedCooldown(String),
    PreferredUnavailable(String),
    DryRunSwitchBack { node: String, delay: i64 },
    SwitchedBack { node: String, delay: i64 },
    SwitchBackFailed { node: String, error: String },
}

/// 当前节点健康时处理自动切回与偏好学习。
///
/// * 自动故障切换留下待切回标记后，只要偏好节点恢复健康（无论过了多久、是否已超过冷却），
///   下一次巡检就切回偏好并清除标记；待切回期间偏好仍不可用或不在列表时保持备用节点与原偏好，
///   以便节点恢复（重新启用或改回原名）后继续切回。
/// * 手动切换（`record_manual_preference`）会更新偏好并清除待切回标记，因此不会被旧偏好切回。
/// * 无待切回标记时延续基线行为：偏好为空、失效或与当前节点不同（如 `up --node` /
///   `apply --node` 换节点）时把偏好学习为当前 active，避免永久保留已删除/禁用节点的失效偏好。
fn handle_healthy_state(
    st: &mut AutopilotState,
    active: Option<&str>,
    pref_valid: bool,
    now: f64,
    dry_run: bool,
    probe: impl Fn(&str) -> Option<i64>,
    switch_fn: impl Fn(&str) -> (bool, String),
) -> HealthyAction {
    if st.pending_switch_back {
        let Some(pname) = st.preferred.clone() else {
            st.pending_switch_back = false;
            return HealthyAction::ClearedPending;
        };
        if active == Some(pname.as_str()) {
            st.pending_switch_back = false;
            return HealthyAction::ClearedPending;
        }
        if !pref_valid {
            return HealthyAction::KeptBackup;
        }
        if in_cooldown(st, now) {
            return HealthyAction::SkippedCooldown(pname);
        }
        let Some(delay) = probe(&pname) else {
            return HealthyAction::PreferredUnavailable(pname);
        };
        if dry_run {
            return HealthyAction::DryRunSwitchBack { node: pname, delay };
        }
        let (good, out) = switch_fn(&pname);
        if good {
            st.last_switch_ts = now;
            st.pending_switch_back = false;
            HealthyAction::SwitchedBack { node: pname, delay }
        } else {
            HealthyAction::SwitchBackFailed {
                node: pname,
                error: out,
            }
        }
    } else if !pref_valid || st.preferred.as_deref() != active {
        if let Some(a) = active {
            st.preferred = Some(a.to_string());
            HealthyAction::LearnedPreferred(a.to_string())
        } else {
            st.preferred = None;
            HealthyAction::Noop
        }
    } else {
        HealthyAction::Noop
    }
}

fn node_priority(n: &Value) -> (u8, u8) {
    let is_backup = if truthy(n.get("backup")) { 1u8 } else { 0u8 };
    let is_hy2 = if n.get("type").and_then(Value::as_str) == Some("hysteria2") {
        0u8
    } else {
        1u8
    };
    (is_backup, is_hy2)
}

/// 恢复偏好排序：用户指定偏好最前；否则 hy2 主力 → 其他主力 → backup（同组按延迟）。
pub fn recovery_order(
    target_pref: Option<&str>,
    active: Option<&str>,
    nodes: &[Value],
    delays: &HashMap<String, Option<i64>>,
) -> Vec<String> {
    let mut list = candidate_nodes(active, nodes);
    if let Some(p) = target_pref {
        list.retain(|n| node_name(n) != p);
        if let Some(pn) = nodes.iter().find(|n| node_name(n) == p) {
            list.insert(0, pn.clone());
        }
    }
    list.sort_by_key(|n| {
        let (bk, hy2) = node_priority(n);
        let is_pref = target_pref == Some(node_name(n).as_str());
        let pref_rank = if target_pref.is_some() {
            if is_pref {
                0u8
            } else {
                1u8
            }
        } else {
            0u8
        };
        let delay = delays
            .get(&node_name(n))
            .and_then(|d| *d)
            .unwrap_or(i64::MAX);
        (pref_rank, bk, hy2, delay)
    });
    list.into_iter().map(|n| node_name(&n)).collect()
}

/// 快速复核 3 轮（每轮间隔 2 秒）：3 轮全部失败才判定真故障，任一轮成功即判定为瞬时抖动。
fn confirm_failure_with(mut probe: impl FnMut() -> bool, mut sleep: impl FnMut()) -> bool {
    let mut fails = 0;
    for i in 0..CONFIRM_FAIL_ROUNDS {
        if !probe() {
            fails += 1;
        } else {
            return false;
        }
        if i + 1 < CONFIRM_FAIL_ROUNDS {
            sleep();
        }
    }
    fails == CONFIRM_FAIL_ROUNDS
}

fn confirm_failure(paths: &Paths) -> bool {
    confirm_failure_with(|| health_with(paths, 1, 6).0, || sleep_secs(2))
}

/// 拉起内核：非 TUN 走 `up`；TUN 优先 helperd（免密），再退 `sudo -n`。
pub fn ensure_core_up(paths: &Paths, tun: bool) -> bool {
    if core_running(paths) {
        return true;
    }
    let cli = paths.cli_bin().to_string_lossy().to_string();
    if tun {
        let client = HelperClient::with_timeout(DEFAULT_SOCKET_PATH, Duration::from_secs(95));
        let args = vec!["--tun".to_string()];
        if client.call("up", &args).map(|r| r.is_ok()).unwrap_or(false) {
            sleep_secs(2);
            if core_running(paths) {
                return true;
            }
        }
        run_cmd(&["sudo".to_string(), "-n".to_string(), cli, "up".to_string(), "--tun".to_string()], 90);
    } else {
        run_cmd(&[cli, "up".to_string()], 60);
    }
    sleep_secs(2);
    core_running(paths)
}

/// 校验当前 selector 实际指向（如果与 nodes.json 不一致以运行中的内核为准）。
fn current_node(paths: &Paths, active: &Option<String>) -> Option<String> {
    clash::live_active(paths, None).or_else(|| active.clone())
}

// --------------------------------------------------------------------------- 主流程

/// `umbra watchdog` 主入口。
pub fn cmd_watchdog(paths: &Paths, args: &WatchdogArgs) -> i32 {
    let _ = fs::create_dir_all(paths.runtime_dir());
    let lock_path = paths.runtime_dir().join("watchdog.lock");
    let _lock = match FileLock::acquire_nonblocking(&lock_path) {
        Ok(Some(lock)) => lock,
        Ok(None) | Err(_) => {
            log(paths, "上一次看门狗还在跑，跳过", true);
            return 0;
        }
    };

    let cli = paths.cli_bin().to_string_lossy().to_string();

    // 日志体积上限：每轮顺手压一次，失败只记一笔，不影响后续体检。
    let (rc, trim_out) = run_cmd(
        &[cli.clone(), "log-trim".to_string(), "--quiet".to_string()],
        30,
    );
    if rc != 0 {
        log(
            paths,
            &format!(
                "日志压缩跳过（忽略）：{}",
                truncate_chars(trim_out.trim(), 200)
            ),
            true,
        );
    }

    let (active_file, nodes) = load_nodes(paths);
    if nodes.is_empty() {
        log(paths, "nodes.json 里没有可用节点", true);
        notify("Umbra 守护", "nodes.json 里没有可用节点");
        return 1;
    }

    let tun = tun_enabled(paths);
    if !ensure_core_up(paths, tun) {
        log(paths, "内核启动失败（含特权助手 / sudo -n）", true);
        if tun {
            run_cmd(&[cli.clone(), "dns".to_string(), "off".to_string()], 30);
        }
        notify(
            "Umbra：代理未运行",
            "自动拉起失败，请点击菜单栏图标重试或重启 App",
        );
        return 1;
    }

    if sysproxy_offline(paths) == Some(true) && !tun {
        log(paths, "检测到系统代理被关闭 → 自动重新打开", true);
        run_cmd(&[cli.clone(), "sysproxy".to_string(), "on".to_string()], 30);
    }

    if tun {
        let (rc, o) = run_cmd(&[cli.clone(), "dns".to_string(), "state".to_string()], 30);
        let lines: Vec<&str> = o
            .lines()
            .filter(|l| l.contains(':') && !l.trim().is_empty())
            .collect();
        if rc == 0 && !lines.is_empty() && !lines.iter().all(|l| l.contains("→ TUN")) {
            log(paths, "TUN 在跑但系统 DNS 偏移 → 自动纠回", true);
            run_cmd(&[cli.clone(), "dns".to_string(), "on".to_string()], 60);
        }
    }

    let mut st = load_state(paths);
    let active = current_node(paths, &active_file);
    let active_display = active.as_deref().unwrap_or("None");

    // 学习手动选择：preferred 为空且当前正常时记录一次；后续用户在健康时手动切节点则更新 preferred。
    if st.preferred.is_none() {
        if let Some(a) = active.clone() {
            st.preferred = Some(a);
        }
    }
    let pref_before = st.preferred.clone();

    let (ok, target) = health(paths);
    let now = now_secs();

    if ok {
        let pref_valid = st
            .preferred
            .as_ref()
            .map(|p| nodes.iter().any(|n| node_name(n) == *p))
            .unwrap_or(false);
        let action = handle_healthy_state(
            &mut st,
            active.as_deref(),
            pref_valid,
            now,
            args.dry_run,
            |name| probe_node_delay(paths, name),
            |name| switch(paths, name),
        );
        match action {
            HealthyAction::SwitchedBack { node, delay } => {
                log(paths, &format!("已自动切回偏好节点 {node}（{delay} ms）"), true);
            }
            HealthyAction::SwitchBackFailed { node, error } => {
                log(paths, &format!("切回偏好 {node} 失败：{error}"), true);
            }
            HealthyAction::DryRunSwitchBack { node, delay } => {
                log(paths, &format!("[dry-run] 偏好节点 {node} 可用（{delay} ms），将切回"), true);
            }
            HealthyAction::PreferredUnavailable(node) => {
                log(paths, &format!("偏好节点 {node} 仍不可用，继续使用当前节点"), true);
            }
            HealthyAction::KeptBackup => {
                log(paths, "偏好节点不在节点列表中，继续使用当前节点", true);
            }
            HealthyAction::SkippedCooldown(node) => {
                log(paths, &format!("距上次切换不足冷却时间，暂不切回偏好 {node}"), true);
            }
            HealthyAction::LearnedPreferred(_)
            | HealthyAction::ClearedPending
            | HealthyAction::Noop => {}
        }

        log(paths, &format!("当前节点 {active_display} 正常（{target}）"), true);
        if !args.dry_run {
            save_state(paths, &st);
            update_due_subs(paths, args.quiet);
        }
        return 0;
    }

    // 健康探测首次失败 → 连续复核 3 轮再下结论。
    log(paths, &format!("当前节点 {active_display} 首次探测失败，开始复核…"), true);
    if !confirm_failure(paths) {
        log(paths, "复核期间恢复，判定为瞬时抖动，不切换", true);
        if !args.dry_run {
            save_state(paths, &st);
            update_due_subs(paths, args.quiet);
        }
        return 0;
    }
    if !args.dry_run {
        save_state(paths, &st);
    }

    if in_cooldown(&st, now) {
        log(paths, "距上次切换不足冷却时间，跳过本次故障切换", true);
        return 1;
    }

    let candidates = candidate_nodes(active.as_deref(), &nodes);
    if args.dry_run {
        for n in &candidates {
            log(paths, &format!("  候选：{} ({})", node_name(n), node_desc(n)), false);
        }
        return 0;
    }

    let mut delays: HashMap<String, Option<i64>> = HashMap::new();
    for n in &candidates {
        let name = node_name(n);
        delays.insert(name.clone(), probe_node_delay(paths, &name));
    }
    let pref_for_fail = st
        .preferred
        .clone()
        .filter(|p| Some(p.as_str()) != active.as_deref());
    let order = recovery_order(
        pref_for_fail.as_deref(),
        active.as_deref(),
        &nodes,
        &delays,
    );

    for name in &order {
        let (good, out) = switch(paths, name);
        if !good {
            log(paths, &format!("  切到 {name} 失败：{out}"), true);
            continue;
        }
        sleep_millis(600);
        let (alive, _) = health_with(paths, 1, 6);
        if alive {
            mark_auto_switch(&mut st, pref_before.clone(), Some(name.as_str()), now_secs());
            save_state(paths, &st);
            log(paths, &format!("{active_display} 故障 → 已静默切到 {name}"), true);
            return 0;
        }
        log(paths, &format!("  {name} 切换后流量验证失败，继续下一个"), true);
    }

    log(paths, "所有候选节点均不可用，切回原节点", true);
    if let Some(active_name) = active.as_deref().filter(|s| !s.is_empty()) {
        let (good, _) = switch(paths, active_name);
        if good {
            mark_auto_switch(&mut st, pref_before, Some(active_name), now_secs());
            save_state(paths, &st);
        }
    }
    notify(
        "Umbra：所有线路暂不可用",
        "已尝试全部自动切换，稍后将自动重试",
    );
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    fn setup() -> (TempDir, Paths) {
        let td = TempDir::new().unwrap();
        let paths = Paths::new(td.path());
        fs::create_dir_all(paths.runtime_dir()).unwrap();
        (td, paths)
    }

    #[test]
    fn mixed_port_prefers_overrides_then_nodes_then_default() {
        let (_td, paths) = setup();
        assert_eq!(mixed_port(&paths), 10808);

        fs::write(paths.nodes_json(), r#"{"client":{"mixed_port":10818}}"#).unwrap();
        assert_eq!(mixed_port(&paths), 10818);

        fs::write(
            paths.runtime_dir().join("overrides.json"),
            r#"{"mixed_port":10828}"#,
        )
        .unwrap();
        assert_eq!(mixed_port(&paths), 10828);

        // 空值/无效值回退行为与 Python 一致
        fs::write(
            paths.runtime_dir().join("overrides.json"),
            r#"{"mixed_port":null}"#,
        )
        .unwrap();
        assert_eq!(mixed_port(&paths), 10818);

        fs::write(
            paths.runtime_dir().join("overrides.json"),
            r#"{"mixed_port":"abc"}"#,
        )
        .unwrap();
        assert_eq!(mixed_port(&paths), 10808);
    }

    #[test]
    fn load_nodes_filters_disabled() {
        let (_td, paths) = setup();
        fs::write(
            paths.nodes_json(),
            r#"{"active":"a","nodes":[{"name":"a"},{"name":"b","disabled":true},{"name":"c","disabled":false}]}"#,
        )
        .unwrap();
        let (active, nodes) = load_nodes(&paths);
        assert_eq!(active.as_deref(), Some("a"));
        let names: Vec<String> = nodes.iter().map(node_name).collect();
        assert_eq!(names, vec!["a", "c"]);
    }

    #[test]
    fn subs_due_checks_interval_and_missing_last_update() {
        let (_td, paths) = setup();
        let now = 1_800_000_000.0_f64;
        let subs = json!({
            "subscriptions": [
                {"name": "due_old", "interval_hours": 24, "last_update": now - 25.0 * 3600.0},
                {"name": "fresh", "interval_hours": 24, "last_update": now - 3600.0},
                {"name": "default_interval_due", "last_update": now - 25.0 * 3600.0},
                {"name": "default_interval_fresh", "last_update": now - 23.0 * 3600.0},
                {"name": "never_updated"},
                {"name": "zero_interval_defaults_24", "interval_hours": 0, "last_update": now - 23.0 * 3600.0},
                {"name": "fractional", "interval_hours": 1.5, "last_update": now - 1.6 * 3600.0}
            ]
        });
        fs::write(paths.subs_json(), serde_json::to_string(&subs).unwrap()).unwrap();
        let due = subs_due_at(&paths, now);
        assert_eq!(
            due,
            vec![
                "due_old",
                "default_interval_due",
                "never_updated",
                "fractional"
            ]
        );
    }

    #[test]
    fn subs_due_uses_real_clock_and_handles_missing_file() {
        let (_td, paths) = setup();
        assert!(subs_due(&paths).is_empty());

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let subs = json!({
            "subscriptions": [
                {"name": "due", "interval_hours": 1, "last_update": now - 7200.0},
                {"name": "not_due", "interval_hours": 1, "last_update": now - 60.0},
                {"name": "never"}
            ]
        });
        fs::write(paths.subs_json(), serde_json::to_string(&subs).unwrap()).unwrap();
        assert_eq!(subs_due(&paths), vec!["due", "never"]);
    }

    #[test]
    fn candidate_selection_prefers_primary_and_sorts_by_delay() {
        let nodes = vec![
            json!({"name": "active", "type": "vmess", "server": "a", "port": 443}),
            json!({"name": "backup-fast", "backup": true}),
            json!({"name": "primary-slow", "server": "p1"}),
            json!({"name": "backup-slow", "backup": true}),
            json!({"name": "primary-fast", "server": "p2"}),
            json!({"name": "primary-unknown"}),
        ];

        let plain = candidate_nodes(Some("active"), &nodes);
        let plain_names: Vec<String> = plain.iter().map(node_name).collect();
        assert_eq!(
            plain_names,
            vec![
                "primary-slow",
                "primary-fast",
                "primary-unknown",
                "backup-fast",
                "backup-slow"
            ]
        );

        let mut delays: HashMap<String, Option<i64>> = HashMap::new();
        delays.insert("primary-slow".into(), Some(180));
        delays.insert("primary-fast".into(), Some(40));
        delays.insert("primary-unknown".into(), None);
        delays.insert("backup-fast".into(), Some(10));
        delays.insert("backup-slow".into(), Some(90));

        let ordered = order_candidates_by_delay(Some("active"), &nodes, &delays);
        let names: Vec<String> = ordered.iter().map(node_name).collect();
        // backup 节点即使延迟更低也排在主力之后
        assert_eq!(
            names,
            vec![
                "primary-fast",
                "primary-slow",
                "primary-unknown",
                "backup-fast",
                "backup-slow"
            ]
        );
        assert!(!names.contains(&"active".to_string()));
    }

    #[test]
    fn update_due_subs_invokes_cli_bin_with_all_and_quiet() {
        let (_td, paths) = setup();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let subs = json!({
            "subscriptions": [
                {"name": "s1", "interval_hours": 1, "last_update": now - 7200.0},
                {"name": "s2", "interval_hours": 1, "last_update": now - 7200.0}
            ]
        });
        fs::write(paths.subs_json(), serde_json::to_string(&subs).unwrap()).unwrap();

        type Calls = Arc<Mutex<Vec<(Vec<String>, u64)>>>;
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let calls_clone = calls.clone();
        let runner = move |argv: &[String], timeout: u64| -> (i32, String) {
            calls_clone.lock().unwrap().push((argv.to_vec(), timeout));
            (0, "l1\nl2\nl3\nl4\nl5\nl6".to_string())
        };
        let rc = update_due_subs_with(&paths, true, Some(&runner));
        assert_eq!(rc, 0);

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        let (argv, timeout) = &recorded[0];
        assert_eq!(argv[0], paths.cli_bin().to_string_lossy());
        assert_eq!(&argv[1..], &["sub", "update", "--all", "--quiet"]);
        assert_eq!(*timeout, 900);
        drop(recorded);

        let log_text = fs::read_to_string(paths.runtime_dir().join("watchdog.log")).unwrap();
        assert!(log_text.contains("s1"));
        assert!(log_text.contains("s2"));
        assert!(log_text.contains("rc=0"));
        assert!(log_text.contains("l2"));
        assert!(!log_text.contains("l1"));
    }

    #[test]
    fn update_due_subs_no_due_does_not_call_runner() {
        let (_td, paths) = setup();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let subs = json!({
            "subscriptions": [
                {"name": "fresh", "interval_hours": 24, "last_update": now - 60.0}
            ]
        });
        fs::write(paths.subs_json(), serde_json::to_string(&subs).unwrap()).unwrap();

        let called = Arc::new(Mutex::new(false));
        let called_clone = called.clone();
        let runner = move |_argv: &[String], _timeout: u64| -> (i32, String) {
            *called_clone.lock().unwrap() = true;
            (0, String::new())
        };
        let rc = update_due_subs_with(&paths, true, Some(&runner));
        assert_eq!(rc, 0);
        assert!(!*called.lock().unwrap());
    }

    #[test]
    fn applescript_escape_handles_quotes_and_backslashes() {
        assert_eq!(escape_applescript("a\"b\\c"), "a\\\"b\\\\c");
    }

    #[test]
    fn recovery_order_prefers_explicit_then_hy2_then_backup() {
        let nodes = vec![
            json!({"name":"cur", "type":"hysteria2"}),
            json!({"name":"reality", "type":"vless"}),
            json!({"name":"hy2-alt", "type":"hysteria2"}),
            json!({"name":"gcp", "type":"hysteria2", "backup":true}),
        ];
        let mut delays = HashMap::new();
        delays.insert("reality".to_string(), Some(20));
        delays.insert("hy2-alt".to_string(), Some(80));
        delays.insert("gcp".to_string(), Some(5));

        let no_pref = recovery_order(None, Some("cur"), &nodes, &delays);
        assert_eq!(no_pref, vec!["hy2-alt", "reality", "gcp"]);

        let with_pref = recovery_order(Some("reality"), Some("cur"), &nodes, &delays);
        assert_eq!(with_pref, vec!["reality", "hy2-alt", "gcp"]);
    }

    #[test]
    fn state_roundtrip_and_cooldown() {
        let (_td, paths) = setup();
        let now = now_secs();
        let st = AutopilotState {
            preferred: Some("vps-hy2".into()),
            last_switch_ts: now - 10.0,
            pending_switch_back: true,
        };
        save_state(&paths, &st);
        let loaded = load_state(&paths);
        assert_eq!(loaded.preferred.as_deref(), Some("vps-hy2"));
        assert!(loaded.pending_switch_back);
        assert!(in_cooldown(&loaded, now));
        assert!(!in_cooldown(&loaded, now + SWITCH_COOLDOWN_SECS as f64 + 1.0));
    }

    #[test]
    fn record_manual_preference_clears_auto_switch() {
        let (_td, paths) = setup();
        let now = now_secs();
        save_state(
            &paths,
            &AutopilotState {
                preferred: Some("old".into()),
                last_switch_ts: now - 5.0,
                pending_switch_back: true,
            },
        );
        record_manual_preference(&paths, "manual");
        let loaded = load_state(&paths);
        assert_eq!(loaded.preferred.as_deref(), Some("manual"));
        assert_eq!(loaded.last_switch_ts, 0.0);
        assert!(!loaded.pending_switch_back);
        assert!(!in_cooldown(&loaded, now));
    }

    #[test]
    fn load_state_accepts_legacy_json_without_pending_field() {
        let (_td, paths) = setup();
        // 旧版 autopilot.json 没有 pending_switch_back 字段，必须安全加载为 false。
        fs::write(
            state_path(&paths),
            r#"{"preferred":"vps-hy2","last_switch_ts":1234.5}"#,
        )
        .unwrap();
        let loaded = load_state(&paths);
        assert_eq!(loaded.preferred.as_deref(), Some("vps-hy2"));
        assert_eq!(loaded.last_switch_ts, 1234.5);
        assert!(!loaded.pending_switch_back);
    }

    #[test]
    fn mark_auto_switch_preserves_preferred_and_tracks_pending() {
        let t0 = 1_800_000_000.0_f64;
        let mut st = AutopilotState::default();
        mark_auto_switch(&mut st, Some("pref".into()), Some("backup"), t0);
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert_eq!(st.last_switch_ts, t0);
        assert!(st.pending_switch_back);

        // 自动切换后已落在偏好节点本身，无需待切回。
        let mut st = AutopilotState::default();
        mark_auto_switch(&mut st, Some("pref".into()), Some("pref"), t0);
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert!(!st.pending_switch_back);
    }

    #[test]
    fn auto_failover_switches_back_after_long_delay_and_does_not_loop() {
        let t0 = 1_800_000_000.0_f64;
        let mut st = AutopilotState {
            preferred: Some("pref".into()),
            last_switch_ts: t0,
            pending_switch_back: true,
        };
        let called = RefCell::new(Vec::new());
        let now = t0 + 7200.0; // 默认 2 小时巡检周期
        let action = handle_healthy_state(
            &mut st,
            Some("backup"),
            true,
            now,
            false,
            |name| {
                assert_eq!(name, "pref");
                Some(42)
            },
            |name| {
                called.borrow_mut().push(name.to_string());
                (true, String::new())
            },
        );
        assert_eq!(
            action,
            HealthyAction::SwitchedBack {
                node: "pref".into(),
                delay: 42
            }
        );
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert!(!st.pending_switch_back);
        assert_eq!(st.last_switch_ts, now);
        assert_eq!(*called.borrow(), vec!["pref".to_string()]);

        // 切回后的后续巡检不再探测/切换，不产生切回循环。
        let action = handle_healthy_state(
            &mut st,
            Some("pref"),
            true,
            now + 86_400.0,
            false,
            |_| panic!("已回到偏好节点，不应再探测偏好"),
            |_| panic!("已回到偏好节点，不应再切换"),
        );
        assert_eq!(action, HealthyAction::Noop);
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert!(!st.pending_switch_back);
        assert_eq!(st.last_switch_ts, now);

        // 即使距离自动切换已过数天，待切回仍会在下一次健康巡检切回。
        let mut st = AutopilotState {
            preferred: Some("pref".into()),
            last_switch_ts: t0,
            pending_switch_back: true,
        };
        let action = handle_healthy_state(
            &mut st,
            Some("backup"),
            true,
            t0 + 5.0 * 86_400.0,
            false,
            |_| Some(10),
            |_| (true, String::new()),
        );
        assert_eq!(
            action,
            HealthyAction::SwitchedBack {
                node: "pref".into(),
                delay: 10
            }
        );
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert!(!st.pending_switch_back);
    }

    #[test]
    fn auto_failover_keeps_backup_when_preferred_unavailable_or_missing() {
        let t0 = 1_800_000_000.0_f64;
        let mut st = AutopilotState {
            preferred: Some("pref".into()),
            last_switch_ts: t0,
            pending_switch_back: true,
        };
        // 偏好节点仍在列表但探测不通：保持备用节点与原偏好，待切回标记保留。
        let action = handle_healthy_state(
            &mut st,
            Some("backup"),
            true,
            t0 + 7200.0,
            false,
            |_| None,
            |_| panic!("偏好不可用时不应切换"),
        );
        assert_eq!(action, HealthyAction::PreferredUnavailable("pref".into()));
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert_eq!(st.last_switch_ts, t0);
        assert!(st.pending_switch_back);

        // 偏好节点不在节点列表：同样保持备用节点与原偏好，不覆盖 preferred。
        let action = handle_healthy_state(
            &mut st,
            Some("backup"),
            false,
            t0 + 7200.0,
            false,
            |_| panic!("偏好不在列表时不应探测"),
            |_| panic!("偏好不在列表时不应切换"),
        );
        assert_eq!(action, HealthyAction::KeptBackup);
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert_eq!(st.last_switch_ts, t0);
        assert!(st.pending_switch_back);
    }

    #[test]
    fn switch_back_failure_preserves_pending_and_last_switch_ts() {
        let t0 = 1_800_000_000.0_f64;
        let mut st = AutopilotState {
            preferred: Some("pref".into()),
            last_switch_ts: t0,
            pending_switch_back: true,
        };
        let probes = RefCell::new(0);
        let action = handle_healthy_state(
            &mut st,
            Some("backup"),
            true,
            t0 + 7200.0,
            false,
            |name| {
                assert_eq!(name, "pref");
                *probes.borrow_mut() += 1;
                Some(33)
            },
            |name| {
                assert_eq!(name, "pref");
                (false, "switch boom".into())
            },
        );
        assert_eq!(
            action,
            HealthyAction::SwitchBackFailed {
                node: "pref".into(),
                error: "switch boom".into()
            }
        );
        assert_eq!(*probes.borrow(), 1);
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert_eq!(st.last_switch_ts, t0);
        assert!(st.pending_switch_back);
    }

    #[test]
    fn manual_switch_is_not_reverted_by_old_preference() {
        let (_td, paths) = setup();
        let t0 = now_secs();
        // 模拟自动故障切换后的待切回状态：旧偏好 pref，当前在 backup。
        save_state(
            &paths,
            &AutopilotState {
                preferred: Some("pref".into()),
                last_switch_ts: t0,
                pending_switch_back: true,
            },
        );
        // 用户手动切到 manual 节点：偏好更新、待切回清除、自动切换时间戳清零。
        record_manual_preference(&paths, "manual");
        let mut st = load_state(&paths);
        assert_eq!(st.preferred.as_deref(), Some("manual"));
        assert_eq!(st.last_switch_ts, 0.0);
        assert!(!st.pending_switch_back);

        // 之后的健康巡检不会切回旧偏好 pref，preferred 保持手动选择。
        let action = handle_healthy_state(
            &mut st,
            Some("manual"),
            true,
            t0 + 7200.0,
            false,
            |name| panic!("手动切换后不应探测旧偏好 {name}"),
            |name| panic!("手动切换后不应切回旧偏好 {name}"),
        );
        assert_eq!(action, HealthyAction::Noop);
        assert_eq!(st.preferred.as_deref(), Some("manual"));
        assert_eq!(st.last_switch_ts, 0.0);
        assert!(!st.pending_switch_back);
    }

    #[test]
    fn dry_run_and_cooldown_preserve_pending_switch_back() {
        let t0 = 1_800_000_000.0_f64;
        let mut st = AutopilotState {
            preferred: Some("pref".into()),
            last_switch_ts: t0,
            pending_switch_back: true,
        };
        // 冷却期内不切回，状态不变。
        let action = handle_healthy_state(
            &mut st,
            Some("backup"),
            true,
            t0 + 30.0,
            false,
            |_| panic!("冷却期内不应探测"),
            |_| panic!("冷却期内不应切换"),
        );
        assert_eq!(action, HealthyAction::SkippedCooldown("pref".into()));
        assert!(st.pending_switch_back);
        assert_eq!(st.last_switch_ts, t0);

        // dry-run 只报告将切回，不真正切换、不改状态。
        let action = handle_healthy_state(
            &mut st,
            Some("backup"),
            true,
            t0 + 7200.0,
            true,
            |_| Some(25),
            |_| panic!("dry-run 不应真正切换"),
        );
        assert_eq!(
            action,
            HealthyAction::DryRunSwitchBack {
                node: "pref".into(),
                delay: 25
            }
        );
        assert!(st.pending_switch_back);
        assert_eq!(st.preferred.as_deref(), Some("pref"));
        assert_eq!(st.last_switch_ts, t0);
    }

    #[test]
    fn healthy_check_learns_new_active_without_pending_switch_back() {
        let t0 = 1_800_000_000.0_f64;
        // 用户经 up --node / apply --node 换节点：无待切回标记时学习新偏好。
        let mut st = AutopilotState {
            preferred: Some("old".into()),
            last_switch_ts: 0.0,
            pending_switch_back: false,
        };
        let action = handle_healthy_state(
            &mut st,
            Some("new"),
            true,
            t0,
            false,
            |_| panic!("学习偏好时不应探测"),
            |_| panic!("学习偏好时不应切换"),
        );
        assert_eq!(action, HealthyAction::LearnedPreferred("new".into()));
        assert_eq!(st.preferred.as_deref(), Some("new"));
        assert!(!st.pending_switch_back);

        // 已有待切回标记但当前已在偏好节点：清理标记，不再切换。
        let mut st = AutopilotState {
            preferred: Some("pref".into()),
            last_switch_ts: t0,
            pending_switch_back: true,
        };
        let action = handle_healthy_state(
            &mut st,
            Some("pref"),
            true,
            t0 + 7200.0,
            false,
            |_| panic!("已在偏好节点，不应探测"),
            |_| panic!("已在偏好节点，不应切换"),
        );
        assert_eq!(action, HealthyAction::ClearedPending);
        assert!(!st.pending_switch_back);
    }

    #[test]
    fn healthy_check_without_pending_learns_active_when_preferred_invalid() {
        let t0 = 1_800_000_000.0_f64;
        let mut st = AutopilotState {
            preferred: Some("removed".into()),
            last_switch_ts: t0,
            pending_switch_back: false,
        };
        let action = handle_healthy_state(
            &mut st,
            Some("backup"),
            false,
            t0 + 7200.0,
            false,
            |_| panic!("无待切回且偏好失效时不应探测"),
            |_| panic!("无待切回且偏好失效时不应切换"),
        );
        assert_eq!(action, HealthyAction::LearnedPreferred("backup".into()));
        assert_eq!(st.preferred.as_deref(), Some("backup"));
        assert!(!st.pending_switch_back);
        assert_eq!(st.last_switch_ts, t0);
    }

    #[test]
    fn confirm_failure_requires_all_three_rounds_to_fail() {
        let mut probe_calls = 0;
        let mut sleeps = 0;
        let failed = confirm_failure_with(
            || {
                probe_calls += 1;
                false
            },
            || sleeps += 1,
        );
        assert!(failed);
        assert_eq!(probe_calls, CONFIRM_FAIL_ROUNDS);
        assert_eq!(sleeps, CONFIRM_FAIL_ROUNDS - 1);
    }

    #[test]
    fn confirm_failure_returns_false_when_any_round_succeeds() {
        for success_round in 0..CONFIRM_FAIL_ROUNDS {
            let mut round = 0;
            let mut sleeps = 0;
            let failed = confirm_failure_with(
                || {
                    let ok = round == success_round;
                    round += 1;
                    ok
                },
                || sleeps += 1,
            );
            assert!(!failed, "第 {} 轮成功应判瞬时抖动", success_round + 1);
            assert_eq!(round, success_round + 1);
            assert_eq!(sleeps, success_round);
        }
    }
}
