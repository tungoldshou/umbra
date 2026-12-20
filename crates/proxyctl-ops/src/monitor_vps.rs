//! VPS 监控：流量用量 + 服务健康 + 线路延迟。
//!
//! 对应 Python 版 `monitor-vps.py`：
//! * 流量统计来自 hysteria 的 trafficStats（服务端 127.0.0.1:9999），经 ssh 读取，不暴露公网；
//! * trafficStats 是内存计数，服务重启就归零 —— 本地用「累计偏移 + 当月份」记账；
//! * 套餐流量未知时按 `DEFAULT_QUOTA_GB` 估算；
//! * 服务端地址 / SSH 端口 / stats secret 放在 `monitor-vps.local.json`，环境变量可覆盖；
//! * 只读，不做任何切换（切换交给 watchdog，避免两者抢动作）。
//!
//! 所有路径通过 [`Paths`] 注入；测试使用临时目录隔离，不触碰真实宿主机与网络。

use crate::util::{json_line, json_pretty, now_iso};
use chrono::{Datelike, Local, SecondsFormat};
use proxyctl_core::config::{self, truthy, value_to_i64, value_to_string};
use proxyctl_core::io_utils::atomic_write;
use proxyctl_core::Paths;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const LATENCY_URL: &str = "https://www.gstatic.com/generate_204";
pub const LATENCY_WARN_MS: i64 = 3000;
pub const DEFAULT_QUOTA_GB: f64 = 2000.0;
pub const WARN_RATIO: f64 = 0.80;
pub const CRIT_RATIO: f64 = 0.95;
pub const CONFIG_HINT: &str = "缺少服务端连接信息：把 monitor-vps.local.example.json 复制为 \
monitor-vps.local.json 并填入 vps_host / vps_ssh_port / stats_secret\
（chmod 600；该文件已在 .gitignore 中）。";

#[derive(Debug, Clone, Default)]
pub struct MonitorArgs {
    pub speed: bool,
    pub quiet: bool,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorConfig {
    pub vps_host: String,
    pub vps_ssh_port: u16,
    pub vps_user: String,
    pub stats_secret: String,
    pub stats_url: String,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            vps_host: String::new(),
            vps_ssh_port: 22,
            vps_user: "root".to_string(),
            stats_secret: String::new(),
            stats_url: "http://127.0.0.1:9999/traffic".to_string(),
        }
    }
}

impl MonitorConfig {
    pub fn configured(&self) -> bool {
        !self.vps_host.is_empty() && !self.stats_secret.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrafficSample {
    pub total: i64,
    pub per_id: BTreeMap<String, i64>,
}

// --------------------------------------------------------------------------- 配置

fn conf_value<F>(local: &Value, key: &str, env_name: &str, default: &str, get_env: &F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(v) = get_env(env_name) {
        if !v.is_empty() {
            return v;
        }
    }
    match local.get(key) {
        None | Some(Value::Null) => default.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => value_to_string(v),
    }
}

fn build_monitor_config<F>(local: &Value, get_env: F) -> MonitorConfig
where
    F: Fn(&str) -> Option<String>,
{
    let host = conf_value(local, "vps_host", "PROXYCTL_VPS_HOST", "", &get_env);
    let port_raw = conf_value(
        local,
        "vps_ssh_port",
        "PROXYCTL_VPS_SSH_PORT",
        "22",
        &get_env,
    );
    let port = port_raw.trim().parse::<u16>().unwrap_or(22);
    let user = conf_value(local, "vps_user", "PROXYCTL_VPS_USER", "root", &get_env);
    let secret = conf_value(local, "stats_secret", "PROXYCTL_STATS_SECRET", "", &get_env);
    let url = conf_value(
        local,
        "stats_url",
        "PROXYCTL_STATS_URL",
        "http://127.0.0.1:9999/traffic",
        &get_env,
    );
    MonitorConfig {
        vps_host: host,
        vps_ssh_port: port,
        vps_user: user,
        stats_secret: secret,
        stats_url: url,
    }
}

/// 环境变量 > monitor-vps.local.json > 默认值。
pub fn load_monitor_config(paths: &Paths) -> MonitorConfig {
    let path = paths.monitor_local_config();
    let local = match fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) if v.is_object() => v,
            Ok(_) => json!({}),
            Err(e) => {
                let name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "monitor-vps.local.json".to_string());
                eprintln!("读取 {name} 失败：{e}");
                json!({})
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "monitor-vps.local.json".to_string());
            eprintln!("读取 {name} 失败：{e}");
            json!({})
        }
    };
    build_monitor_config(&local, |k| std::env::var(k).ok())
}

/// SSH 命令前缀；未配置时返回 None。
pub fn monitor_ssh_argv(cfg: &MonitorConfig) -> Option<Vec<String>> {
    if !cfg.configured() {
        return None;
    }
    Some(vec![
        "ssh".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
        "-p".to_string(),
        cfg.vps_ssh_port.to_string(),
        format!("{}@{}", cfg.vps_user, cfg.vps_host),
    ])
}

// --------------------------------------------------------------------------- 小工具

/// 与 watchdog 共用同一端口解析逻辑（overrides.json → nodes.json → 10808）。
pub fn mixed_port(paths: &Paths) -> u16 {
    crate::watchdog::mixed_port(paths)
}

fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
    });
    if safe {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn round_to(x: f64, digits: i32) -> f64 {
    let factor = 10_f64.powi(digits);
    (x * factor).round() / factor
}

/// 近似 Python `f"{n:g}"`：整数不带小数点，其他保留最短表示。
fn fmt_g(n: f64) -> String {
    if n == 0.0 {
        return "0".to_string();
    }
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e15 {
        return format!("{}", n as i64);
    }
    format!("{n}")
}

/// 近似 Python `str(float)`：整数值浮点数保留 `.0`。
fn fmt_py_float(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 {
        format!("{n:.1}")
    } else {
        format!("{n}")
    }
}

pub fn human_bytes(mut n: f64) -> String {
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if n.abs() < 1024.0 || unit == "TB" {
            return format!("{n:.1}{unit}");
        }
        n /= 1024.0;
    }
    format!("{n:.1}TB")
}

/// 运行外部命令，支持 stdin 与超时；返回 (rc, stdout+stderr)。
fn run_io(cmd: &[String], timeout_secs: u64, stdin_text: Option<&str>) -> (i32, String) {
    if cmd.is_empty() {
        return (1, "empty command".to_string());
    }
    let mut command = Command::new(&cmd[0]);
    command
        .args(&cmd[1..])
        .stdin(if stdin_text.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => return (1, format!("{e}")),
    };
    if let Some(text) = stdin_text {
        if let Some(mut stdin) = child.stdin.take() {
            let data = text.as_bytes().to_vec();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&data);
            });
        }
    }
    let (tx_out, rx_out) = mpsc::channel::<Vec<u8>>();
    let (tx_err, rx_err) = mpsc::channel::<Vec<u8>>();
    if let Some(mut p) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            let _ = tx_out.send(buf);
        });
    } else {
        let _ = tx_out.send(Vec::new());
    }
    if let Some(mut p) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            let _ = tx_err.send(buf);
        });
    } else {
        let _ = tx_err.send(Vec::new());
    }

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= Duration::from_secs(timeout_secs) {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break None,
        }
    };
    let collect = |rx: mpsc::Receiver<Vec<u8>>| -> Vec<u8> {
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default()
    };
    let mut combined = collect(rx_out);
    combined.extend_from_slice(&collect(rx_err));
    if timed_out {
        return (124, "timeout".to_string());
    }
    let text = String::from_utf8_lossy(&combined).to_string();
    match status {
        Some(st) => (st.code().unwrap_or(-1), text),
        None => (1, text),
    }
}

/// 通过 ssh 在服务端执行命令；未配置时返回 (2, CONFIG_HINT)。
pub fn ssh_run(
    paths: &Paths,
    cfg: &MonitorConfig,
    remote_cmd: &str,
    timeout_secs: u64,
    stdin_text: Option<&str>,
) -> (i32, String) {
    let _ = paths;
    let Some(mut argv) = monitor_ssh_argv(cfg) else {
        return (2, CONFIG_HINT.to_string());
    };
    argv.push(remote_cmd.to_string());
    run_io(&argv, timeout_secs, stdin_text)
}

pub fn load_state(paths: &Paths) -> Value {
    match fs::read_to_string(paths.monitor_state_file()) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) if v.is_object() => v,
            _ => json!({}),
        },
        Err(_) => json!({}),
    }
}

pub fn save_state(paths: &Paths, st: &Value) -> Result<(), String> {
    let body = config::pretty_json(st);
    atomic_write(&paths.monitor_state_file(), body.as_bytes(), 0o600).map_err(|e| e.to_string())
}

fn log(paths: &Paths, line: &str) {
    let log_path = paths.runtime_dir().join("monitor.log");
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = writeln!(f, "{}  {line}", now_iso());
    }
}

/// macOS 原生通知；失败静默降级为日志。
fn notify(paths: &Paths, title: &str, msg: &str) {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!(
        "display notification {} with title {} sound name \"Glass\"",
        q(msg),
        q(title)
    );
    let (rc, _) = run_io(
        &["osascript".to_string(), "-e".to_string(), script],
        10,
        None,
    );
    if rc != 0 {
        log(paths, &format!("通知发送失败：{title} / {msg}"));
    }
}

fn set_val(st: &mut Value, key: &str, val: Value) {
    if !st.is_object() {
        *st = json!({});
    }
    if let Some(obj) = st.as_object_mut() {
        obj.insert(key.to_string(), val);
    }
}

fn get_i64(st: &Value, key: &str, default: i64) -> i64 {
    st.get(key).and_then(value_to_i64).unwrap_or(default)
}

fn get_opt_i64(st: &Value, key: &str) -> Option<i64> {
    st.get(key).and_then(value_to_i64)
}

// --------------------------------------------------------------------------- 各检查项

/// 服务端两个内核是否都在跑 + 端口是否在听。
pub fn check_services(paths: &Paths, cfg: &MonitorConfig) -> Value {
    let cmd = "echo SVC=$(systemctl is-active hysteria-server),\
$(systemctl is-active xray),$(systemctl is-active ssh);\
echo UDP=$(ss -lunp | grep -c '\"hysteria\"');\
echo TCP=$(ss -lnptu | grep -c '\"xray\"');\
echo NFTHOP=$(nft list tables | grep -c hysteria)";
    let (rc, out) = ssh_run(paths, cfg, cmd, 30, None);
    let raw = out.trim().to_string();
    let mut res = json!({
        "ssh_ok": rc == 0,
        "raw": raw,
    });
    if rc != 0 {
        res["hy2"] = json!(false);
        res["xray"] = json!(false);
        res["ssh"] = json!(false);
        res["udp_listener"] = json!(false);
        res["nft_hop"] = json!(false);
        return res;
    }
    let mut vals: BTreeMap<String, String> = BTreeMap::new();
    for line in out.lines() {
        if let Some((k, v)) = line.split_once('=') {
            vals.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let svc_raw = vals.get("SVC").cloned().unwrap_or_default();
    let svc: Vec<&str> = svc_raw.split(',').collect();
    let hy2 = svc.first().map(|s| *s == "active").unwrap_or(false);
    let xray = svc.get(1).map(|s| *s == "active").unwrap_or(false);
    let ssh = svc.get(2).map(|s| *s == "active").unwrap_or(false);
    let udp_listener = vals
        .get("UDP")
        .map(|s| {
            let t = s.trim();
            t != "0" && !t.is_empty()
        })
        .unwrap_or(false);
    let nft_hop = vals
        .get("NFTHOP")
        .map(|s| {
            let t = s.trim();
            t != "0" && !t.is_empty()
        })
        .unwrap_or(false);
    res["hy2"] = json!(hy2);
    res["xray"] = json!(xray);
    res["ssh"] = json!(ssh);
    res["udp_listener"] = json!(udp_listener);
    res["nft_hop"] = json!(nft_hop);
    res
}

fn parse_traffic_body(body: &str) -> Option<TrafficSample> {
    let data: Value = serde_json::from_str(body).ok()?;
    let obj = data.as_object()?;
    let mut per_id = BTreeMap::new();
    let mut total = 0i64;
    for (k, v) in obj {
        let Some(m) = v.as_object() else {
            continue;
        };
        let tx = m.get("tx").and_then(value_to_i64).unwrap_or(0);
        let rx = m.get("rx").and_then(value_to_i64).unwrap_or(0);
        let b = tx + rx;
        per_id.insert(k.clone(), b);
        total += b;
    }
    Some(TrafficSample { total, per_id })
}

/// 从 trafficStats 拿累计收发字节；返回 `{'total': bytes, 'per_id': {...}}`。
pub fn fetch_traffic(paths: &Paths, cfg: &MonitorConfig) -> Option<TrafficSample> {
    // 密钥不能出现在 argv 里：把 header 从 stdin 交给 curl 的 -K -（curl 配置模式）。
    let cmd = format!("curl -s -m 8 -K - {}", shlex_quote(&cfg.stats_url));
    let stdin_text = format!("header = \"Authorization: {}\"\n", cfg.stats_secret);
    let (rc, out) = ssh_run(paths, cfg, &cmd, 20, Some(&stdin_text));
    if rc != 0 {
        return None;
    }
    let trimmed = out.trim();
    let body = if trimmed.is_empty() {
        ""
    } else {
        trimmed.lines().last().unwrap_or("")
    };
    parse_traffic_body(body)
}

/// 把内存计数换算成「本月累计」，并处理服务重启导致的归零与跨月重置。
pub fn account_traffic(cur_total: i64, st: &mut Value) -> i64 {
    account_traffic_at(cur_total, st, Local::now())
}

fn account_traffic_at(cur_total: i64, st: &mut Value, now: chrono::DateTime<Local>) -> i64 {
    if !st.is_object() {
        *st = json!({});
    }
    let month = now.format("%Y-%m").to_string();
    let today = now.format("%Y-%m-%d").to_string();
    let iso = now.to_rfc3339_opts(SecondsFormat::Secs, false);

    let cur_month = st.get("month").and_then(Value::as_str).unwrap_or("");
    if cur_month != month {
        // 跨月时服务端计数是「进程启动以来」的累计值，直接清 offset 会让
        // used = raw 变成服务启动以来全部流量（月初必报 95% 假警）。
        // 正确做法：把本月第一条采样当作基线，offset 取负值抵消。
        set_val(st, "month", json!(month));
        set_val(st, "used_at_month_start", json!(cur_total));
        set_val(st, "offset", json!(-cur_total));
        set_val(st, "last_raw", json!(cur_total));
        set_val(st, "day_key", json!(today));
        set_val(st, "day_used", json!(0));
        set_val(st, "prev_used", json!(0));
    }
    let last_raw = get_i64(st, "last_raw", 0);
    if cur_total < last_raw {
        // 服务重启/计数器归零
        let offset = get_i64(st, "offset", 0) + last_raw;
        set_val(st, "offset", json!(offset));
    }
    let used = get_i64(st, "offset", 0) + cur_total;
    set_val(st, "last_raw", json!(cur_total));
    set_val(st, "used", json!(used));

    // 当天增量：用上次采样的 used 差值，异常（负/跨月）则记 0
    let prev_used = get_opt_i64(st, "prev_used");
    let prev_at = st.get("prev_at").map(|v| truthy(Some(v))).unwrap_or(false);
    if let Some(pu) = prev_used {
        if prev_at && pu <= used {
            let day_key = st.get("day_key").and_then(Value::as_str).unwrap_or("");
            if day_key != today {
                set_val(st, "day_key", json!(today));
                set_val(st, "day_used", json!(0));
            }
            let day_used = get_i64(st, "day_used", 0) + (used - pu);
            set_val(st, "day_used", json!(day_used));
        } else {
            if st.get("day_key").is_none() {
                set_val(st, "day_key", json!(today));
            }
            if st.get("day_used").is_none() {
                set_val(st, "day_used", json!(0));
            }
        }
    } else {
        if st.get("day_key").is_none() {
            set_val(st, "day_key", json!(today));
        }
        if st.get("day_used").is_none() {
            set_val(st, "day_used", json!(0));
        }
    }
    set_val(st, "prev_used", json!(used));
    set_val(st, "prev_at", json!(iso));
    set_val(st, "updated", json!(iso));
    used
}

/// 经本机代理打一次 204，测实际可用延迟。
pub fn check_latency(paths: &Paths) -> Value {
    let proxy = format!("http://127.0.0.1:{}", mixed_port(paths));
    let cmd = vec![
        "curl".to_string(),
        "-s".to_string(),
        "-o".to_string(),
        "/dev/null".to_string(),
        "-w".to_string(),
        "%{http_code} %{time_total}".to_string(),
        "-x".to_string(),
        proxy,
        "-m".to_string(),
        "10".to_string(),
        LATENCY_URL.to_string(),
    ];
    let (rc, out) = run_io(&cmd, 20, None);
    let trimmed = out.trim();
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if rc != 0 || parts.len() < 2 {
        return json!({
            "ok": false,
            "ms": null,
            "detail": truncate_chars(trimmed, 120),
        });
    }
    let code = parts[0];
    let Ok(t) = parts[1].parse::<f64>() else {
        return json!({
            "ok": false,
            "ms": null,
            "detail": truncate_chars(trimmed, 120),
        });
    };
    json!({
        "ok": code == "204",
        "ms": (t * 1000.0) as i64,
        "detail": format!("http={code}"),
    })
}

pub fn current_node(paths: &Paths) -> String {
    match fs::read_to_string(paths.nodes_json())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|d| d.get("active").cloned())
    {
        Some(Value::String(s)) => s,
        Some(Value::Null) | None => "?".to_string(),
        Some(other) => value_to_string(&other),
    }
}

/// 10MB 下载测速（可选，消耗流量）。
pub fn speed_sample(paths: &Paths) -> Value {
    let proxy = format!("http://127.0.0.1:{}", mixed_port(paths));
    let cmd = vec![
        "curl".to_string(),
        "-s".to_string(),
        "-o".to_string(),
        "/dev/null".to_string(),
        "-x".to_string(),
        proxy,
        "-m".to_string(),
        "60".to_string(),
        "-w".to_string(),
        "%{speed_download} %{time_total}".to_string(),
        "https://speed.cloudflare.com/__down?bytes=10000000".to_string(),
    ];
    let (rc, out) = run_io(&cmd, 80, None);
    let trimmed = out.trim();
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if rc != 0 || parts.len() < 2 {
        return json!({
            "ok": false,
            "mbps": null,
            "detail": truncate_chars(trimmed, 120),
        });
    }
    let (Ok(bps), Ok(t)) = (parts[0].parse::<f64>(), parts[1].parse::<f64>()) else {
        return json!({
            "ok": false,
            "mbps": null,
            "detail": truncate_chars(trimmed, 120),
        });
    };
    json!({
        "ok": true,
        "mbps": round_to(bps * 8.0 / 1_000_000.0, 1),
        "mb_s": round_to(bps / 1_048_576.0, 2),
        "secs": round_to(t, 1),
    })
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let first = chrono::NaiveDate::from_ymd_opt(year, month, 1);
    let next = if month == 12 {
        chrono::NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        chrono::NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    match (first, next) {
        (Some(a), Some(b)) => (b - a).num_days() as u32,
        _ => 30,
    }
}

// --------------------------------------------------------------------------- 主流程

/// `proxyctl monitor-vps` 主入口。
pub fn cmd_monitor_vps(paths: &Paths, args: &MonitorArgs) -> i32 {
    let cfg = load_monitor_config(paths);
    let mut st = load_state(paths);

    if !cfg.configured() {
        println!("{CONFIG_HINT}");
        log(paths, &format!("CONFIG {CONFIG_HINT}"));
        return 2;
    }

    let quota_gb = match st.get("quota_gb") {
        None | Some(Value::Null) => DEFAULT_QUOTA_GB,
        Some(v) => v
            .as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            .unwrap_or(DEFAULT_QUOTA_GB),
    };
    let mut problems: Vec<String> = Vec::new();

    // 1) 服务端健康
    let svc = check_services(paths, &cfg);
    let ssh_ok = svc.get("ssh_ok").and_then(Value::as_bool).unwrap_or(false);
    let svc_bool = |key: &str| -> bool { svc.get(key).and_then(Value::as_bool).unwrap_or(false) };
    if !ssh_ok {
        problems.push("SSH 连不上服务端（可能 IP 被墙或机器挂了）".to_string());
    } else {
        if !svc_bool("hy2") {
            problems.push("hysteria-server 未运行".to_string());
        }
        if !svc_bool("udp_listener") {
            problems.push("hysteria 没有监听 UDP 端口".to_string());
        }
        if !svc_bool("xray") {
            problems.push("xray（Reality 备份）未运行".to_string());
        }
        if !svc_bool("nft_hop") {
            problems.push("端口跳跃 nftables 表不存在".to_string());
        }
    }

    // 2) 流量
    let traffic = if ssh_ok {
        fetch_traffic(paths, &cfg)
    } else {
        None
    };
    let mut used_gb: Option<f64> = None;
    let mut day_gb: Option<f64> = None;
    if traffic.is_none() {
        if ssh_ok {
            problems.push("trafficStats 读不到（服务可能刚重启）".to_string());
        }
    } else if let Some(t) = traffic {
        let used_bytes = account_traffic(t.total, &mut st);
        let u_gb = used_bytes as f64 / 1024_f64.powi(3);
        let d_gb = get_i64(&st, "day_used", 0) as f64 / 1024_f64.powi(3);
        used_gb = Some(u_gb);
        day_gb = Some(d_gb);
        let ratio = if quota_gb != 0.0 {
            u_gb / quota_gb
        } else {
            0.0
        };
        if ratio >= CRIT_RATIO {
            problems.push(format!(
                "本月已用 {:.0}GB / {}GB（{:.0}%，快超了）",
                u_gb,
                fmt_g(quota_gb),
                ratio * 100.0
            ));
        } else if ratio >= WARN_RATIO {
            problems.push(format!(
                "本月已用 {:.0}GB / {}GB（{:.0}%）",
                u_gb,
                fmt_g(quota_gb),
                ratio * 100.0
            ));
        }
        // 按当前速度外推
        let now = Local::now();
        let dim = days_in_month(now.year(), now.month());
        if u_gb > 0.0 && now.day() >= 2 {
            let projected = u_gb / now.day() as f64 * dim as f64;
            if projected > quota_gb {
                problems.push(format!(
                    "按当前速度预计本月 {:.0}GB，会超套餐 {}GB",
                    projected,
                    fmt_g(quota_gb)
                ));
            }
        }
    }

    // 3) 本机线路
    let lat = check_latency(paths);
    let lat_ok = lat.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let lat_ms = lat.get("ms").and_then(Value::as_i64);
    if !lat_ok {
        problems.push(format!(
            "经代理访问 {LATENCY_URL} 失败（{}）",
            lat.get("detail").and_then(Value::as_str).unwrap_or("")
        ));
    } else if let Some(ms) = lat_ms {
        if ms > LATENCY_WARN_MS {
            problems.push(format!("线路延迟偏高 {ms}ms"));
        }
    }

    let node = current_node(paths);
    if node != "vps-hy2" && node != "vps-reality" {
        problems.push(format!(
            "当前出口不是自建节点（{node}），watchdog 应会在下轮切回"
        ));
    }

    let speed = if args.speed {
        Some(speed_sample(paths))
    } else {
        None
    };
    if let Some(sp) = &speed {
        if !sp.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            problems.push(format!(
                "测速失败（{}）",
                sp.get("detail").and_then(Value::as_str).unwrap_or("")
            ));
        }
    }

    set_val(&mut st, "last_check", json!(now_iso()));
    set_val(&mut st, "last_problems", json!(problems));
    if let Err(e) = save_state(paths, &st) {
        eprintln!("保存监控状态失败：{e}");
    }

    let services = json!({
        "hy2": svc_bool("hy2"),
        "xray": svc_bool("xray"),
        "ssh": svc_bool("ssh"),
        "udp_listener": svc_bool("udp_listener"),
        "nft_hop": svc_bool("nft_hop"),
    });
    let result = json!({
        "time": now_iso(),
        "node": node,
        "services": services,
        "traffic": {
            "month_used_gb": used_gb.map(|v| round_to(v, 2)),
            "today_gb": day_gb.map(|v| round_to(v, 3)),
            "quota_gb": quota_gb,
            "month": st.get("month").cloned().unwrap_or(Value::Null),
        },
        "latency_ms": lat.get("ms").cloned().unwrap_or(Value::Null),
        "speed": speed.clone().unwrap_or(Value::Null),
        "problems": problems,
    });

    if args.json {
        println!("{}", json_pretty(&result));
    } else if !problems.is_empty() {
        println!("⚠️  {} 监控发现 {} 个问题：", now_iso(), problems.len());
        for p in &problems {
            println!("   - {p}");
        }
    } else if !args.quiet {
        let used_txt = match used_gb {
            Some(u) => format!("{:.1}/{}GB", u, fmt_g(quota_gb)),
            None => "流量未知".to_string(),
        };
        let spd = match speed.as_ref() {
            Some(sp) if sp.get("ok").and_then(Value::as_bool).unwrap_or(false) => {
                match sp.get("mbps").and_then(Value::as_f64) {
                    Some(m) => format!(" · 测速 {}Mbps", fmt_py_float(m)),
                    None => String::new(),
                }
            }
            _ => String::new(),
        };
        let ms_txt = lat_ms
            .map(|x| x.to_string())
            .unwrap_or_else(|| "None".to_string());
        println!(
            "✔ {} 一切正常 · 出口 {} · 本月 {} · 延迟 {}ms{}",
            now_iso(),
            node,
            used_txt,
            ms_txt,
            spd
        );
    }

    let log_payload = json!({
        "node": node,
        "used_gb": result["traffic"]["month_used_gb"],
        "today_gb": result["traffic"]["today_gb"],
        "latency_ms": lat.get("ms").cloned().unwrap_or(Value::Null),
        "problems": problems,
    });
    log(
        paths,
        &format!(
            "{}{}",
            if problems.is_empty() {
                "OK "
            } else {
                "PROBLEM "
            },
            json_line(&log_payload)
        ),
    );

    if !problems.is_empty() {
        let summary = problems
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        notify(paths, "VPS 监控告警", &summary);
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use tempfile::TempDir;

    #[test]
    fn account_traffic_normal_increment_accumulates_month_and_day() {
        let now1 = Local.with_ymd_and_hms(2026, 3, 10, 10, 0, 0).unwrap();
        let now2 = Local.with_ymd_and_hms(2026, 3, 10, 11, 0, 0).unwrap();
        let mut st = json!({});

        assert_eq!(account_traffic_at(1000, &mut st, now1), 0);
        assert_eq!(st["used"], 0);
        assert_eq!(st["month"], "2026-03");
        assert_eq!(st["offset"], -1000);
        assert_eq!(st["last_raw"], 1000);
        assert_eq!(st["used_at_month_start"], 1000);
        assert_eq!(st["day_used"], 0);

        assert_eq!(account_traffic_at(1500, &mut st, now2), 500);
        assert_eq!(st["used"], 500);
        assert_eq!(st["last_raw"], 1500);
        assert_eq!(st["day_used"], 500);
        assert_eq!(st["day_key"], "2026-03-10");
        assert_eq!(st["prev_used"], 500);
        assert!(st["updated"]
            .as_str()
            .unwrap()
            .starts_with("2026-03-10T11:00:00"));
    }

    #[test]
    fn account_traffic_restart_zero_keeps_offset_and_accumulates() {
        let now1 = Local.with_ymd_and_hms(2026, 3, 10, 10, 0, 0).unwrap();
        let now2 = Local.with_ymd_and_hms(2026, 3, 10, 11, 0, 0).unwrap();
        let now3 = Local.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap();
        let mut st = json!({});

        account_traffic_at(1000, &mut st, now1);
        assert_eq!(account_traffic_at(1500, &mut st, now2), 500);
        // 服务端重启，计数器归零后重新累计到 200
        assert_eq!(account_traffic_at(200, &mut st, now3), 700);
        assert_eq!(st["offset"], 500); // -1000 + 1500
        assert_eq!(st["last_raw"], 200);
        assert_eq!(st["used"], 700);
        assert_eq!(st["day_used"], 700);
    }

    #[test]
    fn account_traffic_cross_month_resets_baseline() {
        let old_now = Local.with_ymd_and_hms(2026, 3, 31, 23, 0, 0).unwrap();
        let new_now = Local.with_ymd_and_hms(2026, 4, 1, 0, 5, 0).unwrap();
        let mut st = json!({});

        account_traffic_at(10_000, &mut st, old_now);
        assert_eq!(account_traffic_at(12_000, &mut st, old_now), 2000);
        assert_eq!(st["used"], 2000);
        assert_eq!(st["month"], "2026-03");

        // 跨月后服务端计数器仍是进程启动以来累计值（20000）
        assert_eq!(account_traffic_at(20_000, &mut st, new_now), 0);
        assert_eq!(st["month"], "2026-04");
        assert_eq!(st["used_at_month_start"], 20_000);
        assert_eq!(st["offset"], -20_000);
        assert_eq!(st["last_raw"], 20_000);
        assert_eq!(st["used"], 0);
        assert_eq!(st["day_key"], "2026-04-01");
        assert_eq!(st["day_used"], 0);
        assert_eq!(st["prev_used"], 0);

        // 同月继续增长按本月基线累计
        assert_eq!(account_traffic_at(20_500, &mut st, new_now), 500);
        assert_eq!(st["used"], 500);
        assert_eq!(st["day_used"], 500);
    }

    #[test]
    fn account_traffic_resets_day_used_on_new_day() {
        let d1 = Local.with_ymd_and_hms(2026, 3, 10, 23, 0, 0).unwrap();
        let d2 = Local.with_ymd_and_hms(2026, 3, 11, 1, 0, 0).unwrap();
        let mut st = json!({});

        account_traffic_at(1000, &mut st, d1);
        account_traffic_at(1400, &mut st, d1);
        assert_eq!(st["day_used"], 400);
        assert_eq!(account_traffic_at(1900, &mut st, d2), 900);
        assert_eq!(st["day_key"], "2026-03-11");
        assert_eq!(st["day_used"], 500);
    }

    #[test]
    fn monitor_ssh_argv_none_when_unconfigured() {
        assert_eq!(monitor_ssh_argv(&MonitorConfig::default()), None);

        let mut cfg = MonitorConfig::default();
        cfg.vps_host = "203.0.113.10".to_string();
        assert_eq!(monitor_ssh_argv(&cfg), None);
        cfg.stats_secret = "secret".to_string();
        let argv = monitor_ssh_argv(&cfg).expect("configured");
        let expected: Vec<String> = vec![
            "ssh",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "StrictHostKeyChecking=yes",
            "-p",
            "22",
            "root@203.0.113.10",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(argv, expected);
    }

    #[test]
    fn monitor_ssh_argv_uses_custom_port_and_user() {
        let cfg = MonitorConfig {
            vps_host: "vps.example.com".to_string(),
            vps_ssh_port: 32438,
            vps_user: "ops".to_string(),
            stats_secret: "s".to_string(),
            stats_url: "http://127.0.0.1:9999/traffic".to_string(),
        };
        let argv = monitor_ssh_argv(&cfg).unwrap();
        let expected: Vec<String> = vec![
            "ssh",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "StrictHostKeyChecking=yes",
            "-p",
            "32438",
            "ops@vps.example.com",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(argv, expected);
    }

    #[test]
    fn build_monitor_config_uses_env_then_file_then_defaults() {
        let local = json!({
            "vps_host": "file-host",
            "vps_ssh_port": 2200,
            "vps_user": "bob",
            "stats_secret": "filesecret",
            "stats_url": "http://127.0.0.1:8888/traffic"
        });
        let cfg = build_monitor_config(&local, |k| match k {
            "PROXYCTL_VPS_HOST" => Some("env-host".to_string()),
            "PROXYCTL_VPS_SSH_PORT" => Some(String::new()),
            "PROXYCTL_STATS_SECRET" => None,
            _ => None,
        });
        assert_eq!(cfg.vps_host, "env-host");
        assert_eq!(cfg.vps_ssh_port, 2200);
        assert_eq!(cfg.vps_user, "bob");
        assert_eq!(cfg.stats_secret, "filesecret");
        assert_eq!(cfg.stats_url, "http://127.0.0.1:8888/traffic");
        assert!(cfg.configured());

        let defaults = build_monitor_config(&json!({}), |_| None);
        assert_eq!(defaults, MonitorConfig::default());
        assert!(!defaults.configured());
    }

    #[test]
    fn parse_traffic_body_sums_tx_and_rx_per_id() {
        let sample = parse_traffic_body(
            r#"{"user1":{"tx":100,"rx":200},"user2":{"tx":"50","rx":25},"bad":123}"#,
        )
        .unwrap();
        assert_eq!(sample.total, 375);
        assert_eq!(sample.per_id.get("user1"), Some(&300));
        assert_eq!(sample.per_id.get("user2"), Some(&75));
        assert!(!sample.per_id.contains_key("bad"));
        assert!(parse_traffic_body("not json").is_none());
    }

    #[test]
    fn state_roundtrip_uses_monitor_state_file() {
        let td = TempDir::new().unwrap();
        let paths = Paths::new(td.path());
        let st = json!({"month": "2026-03", "used": 123});
        save_state(&paths, &st).unwrap();
        assert!(paths.monitor_state_file().exists());
        assert_eq!(load_state(&paths), st);
    }

    #[test]
    fn current_node_reads_active_or_falls_back() {
        let td = TempDir::new().unwrap();
        let paths = Paths::new(td.path());
        assert_eq!(current_node(&paths), "?");
        fs::write(paths.nodes_json(), r#"{"active":"vps-hy2"}"#).unwrap();
        assert_eq!(current_node(&paths), "vps-hy2");
    }

    #[test]
    fn human_bytes_and_shlex_quote_match_python() {
        assert_eq!(human_bytes(512.0), "512.0B");
        assert_eq!(human_bytes(1024.0), "1.0KB");
        assert_eq!(human_bytes(1024.0 * 1024.0 * 3.5), "3.5MB");
        assert_eq!(
            shlex_quote("http://127.0.0.1:9999/traffic"),
            "http://127.0.0.1:9999/traffic"
        );
        assert_eq!(shlex_quote("a b"), "'a b'");
        assert_eq!(shlex_quote("a'b"), "'a'\"'\"'b'");
        assert_eq!(shlex_quote(""), "''");
    }
}
