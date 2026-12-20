//! 节点延迟测试、下载测速与 hysteria2 带宽自动调参。
//!
//! 对应 Python 版 `proxyctl` 的 `cmd_test` / `cmd_speed` / `cmd_tune`：
//! * `test` 通过 Clash API 的 `/proxies/{name}/delay` 测节点延迟；
//! * `speed` 经本机 mixed 端口用 curl 下载测速，支持多并发；
//! * `tune` 临时起一个单节点 bench 实例，逐档位测量 hysteria2 的
//!   `up_mbps` / `down_mbps` 并写回 `nodes.json`。
//!
//! 所有路径均通过 [`Paths`] 注入，测试使用临时目录隔离，不触碰真实宿主机。

use crate::util::{die, err_msg, info, json_line, json_pretty, ok, out, warn};
use chrono::Local;
use proxyctl_core::clash;
use proxyctl_core::config::{
    active_node, core_path, eff_port, enabled_nodes, load_cfg, node_by_name, save_cfg, truthy,
};
use proxyctl_core::io_utils::{atomic_write, run_cmd};
use proxyctl_core::render::{hosts_entries, render_outbound};
use proxyctl_core::Paths;
use proxyctl_sys::platform::SystemRunner;
use proxyctl_sys::proc;
use serde_json::{json, Map, Value};
use std::fs::{self, OpenOptions};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// 自动调参档位：`(up_mbps, down_mbps)`，从高到低逐档测量。
pub const BENCH_LADDER: &[(u32, u32)] = &[
    (1000, 1000),
    (300, 300),
    (200, 200),
    (100, 100),
    (75, 75),
    (50, 50),
    (40, 40),
    (30, 30),
    (20, 20),
    (10, 10),
];

/// `tune --quick` 用的较短档位。
const QUICK_LADDER: &[(u32, u32)] = &[
    (1000, 1000),
    (200, 200),
    (100, 100),
    (75, 75),
    (50, 50),
    (40, 40),
    (30, 30),
    (20, 20),
];

#[derive(Debug, Clone, Default)]
pub struct TestArgs {
    pub nodes: Vec<String>,
    pub json: bool,
}

#[derive(Debug, Clone)]
pub struct SpeedArgs {
    pub node: Option<String>,
    pub mb: usize,
    pub parallel: usize,
    pub rounds: usize,
    pub timeout: u64,
}

impl Default for SpeedArgs {
    fn default() -> Self {
        Self {
            node: None,
            mb: 8,
            parallel: 1,
            rounds: 2,
            timeout: 30,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TuneArgs {
    pub node: Option<String>,
    pub quick: bool,
    pub size: usize,
    pub rounds: usize,
    pub dry_run: bool,
}

impl Default for TuneArgs {
    fn default() -> Self {
        Self {
            node: None,
            quick: false,
            size: 6,
            rounds: 2,
            dry_run: false,
        }
    }
}

// --------------------------------------------------------------------------- 解析与配置

/// 解析 `curl -w "%{speed_download} %{http_code}"` 的输出。
///
/// 只有 HTTP 200 才算成功；返回 `(MB/s, bytes/s, http_code)`。
/// 失败（非 200、字段缺失、速度非法）返回 `None`。
pub fn parse_curl_speed(text: &str) -> Option<(f64, f64, u64)> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let bps: f64 = parts[0].parse().ok()?;
    if !bps.is_finite() || bps < 0.0 {
        return None;
    }
    let code: u64 = parts[1].parse().ok()?;
    if code != 200 {
        return None;
    }
    Some((bps / 1_000_000.0, bps, code))
}

/// 从 bootstrap DNS URL 取出 hostname 与 path，对齐 Python `urlparse` 语义
/// （没有 path 时返回空串，由调用方补默认值 `/dns-query`）。
fn bootstrap_dns_parts(raw: &str) -> (Option<String>, String) {
    let raw = raw.trim();
    let (scheme, rest) = match raw.find("://") {
        Some(idx) => {
            let s = &raw[..idx];
            let valid = !s.is_empty()
                && s.chars()
                    .next()
                    .map(|c| c.is_ascii_alphabetic())
                    .unwrap_or(false)
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
            if valid {
                (s.to_ascii_lowercase(), &raw[idx + 3..])
            } else {
                (String::new(), raw)
            }
        }
        None => (String::new(), raw),
    };
    if scheme.is_empty() {
        return (None, raw.to_string());
    }
    let slash = rest.find('/');
    let query = rest.find('?');
    let hash = rest.find('#');
    let auth_end = [slash, query, hash]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let path_end = [query, hash]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(rest.len());
    let path = match slash {
        Some(s) if s < path_end => rest[s..path_end].to_string(),
        _ => String::new(),
    };
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(stripped) = hostport.strip_prefix('[') {
        stripped
            .find(']')
            .map(|end| stripped[..end].to_ascii_lowercase())
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && !h.contains(':') {
            Some(h.to_ascii_lowercase())
        } else {
            Some(hostport.to_ascii_lowercase())
        }
    } else if !hostport.is_empty() {
        Some(hostport.to_ascii_lowercase())
    } else {
        None
    };
    (host, path)
}

/// 为单个节点生成独立的 bench 配置：只暴露一个 mixed 入站与一个节点出站，
/// DNS 走 bootstrap + hosts，避免主配置里的规则集和 selector 干扰测速。
pub fn bench_config(
    cfg: &Value,
    node: &Value,
    up_mbps: u32,
    down_mbps: u32,
    port: u16,
) -> Value {
    let mut n = node.clone();
    if let Some(obj) = n.as_object_mut() {
        obj.insert("up_mbps".to_string(), json!(up_mbps));
        obj.insert("down_mbps".to_string(), json!(down_mbps));
        obj.insert("name".to_string(), json!("bench"));
    } else {
        n = json!({
            "up_mbps": up_mbps,
            "down_mbps": down_mbps,
            "name": "bench"
        });
    }
    let outbound = render_outbound(&n).unwrap_or(Value::Null);
    let bootstrap_url = cfg
        .get("client")
        .and_then(|c| c.get("bootstrap_dns"))
        .and_then(|v| v.as_str())
        .unwrap_or("https://doh.pub/dns-query");
    let (server, raw_path) = bootstrap_dns_parts(bootstrap_url);
    let path = if raw_path.is_empty() {
        "/dns-query".to_string()
    } else {
        raw_path
    };
    json!({
        "log": {"level": "error", "timestamp": true},
        "dns": {
            "servers": [
                {
                    "type": "https",
                    "tag": "bootstrap",
                    "server": server,
                    "path": path,
                    "domain_resolver": "hosts"
                },
                {
                    "type": "hosts",
                    "tag": "hosts",
                    "predefined": hosts_entries(cfg)
                }
            ],
            "rules": [],
            "final": "bootstrap",
            "independent_cache": true
        },
        "inbounds": [{
            "type": "mixed",
            "tag": "bench",
            "listen": "127.0.0.1",
            "listen_port": port
        }],
        "outbounds": [outbound, {"type": "direct", "tag": "direct"}],
        "route": {
            "default_domain_resolver": {"server": "bootstrap"},
            "final": "bench",
            "rules": [
                {"action": "sniff"},
                {"protocol": ["dns"], "action": "hijack-dns"}
            ]
        }
    })
}

// --------------------------------------------------------------------------- 测速与 bench 实例

/// 经本机 mixed 端口用 curl 下载测速，返回 `(MB/s, bytes/s)`；失败为 `(0, 0)`。
fn curl_speed(port: u16, size: usize, timeout: u64) -> (f64, f64) {
    let url = format!("https://speed.cloudflare.com/__down?bytes={size}");
    let cmd = vec![
        "curl".to_string(),
        "-s".to_string(),
        "-o".to_string(),
        "/dev/null".to_string(),
        "-w".to_string(),
        "%{speed_download} %{http_code}".to_string(),
        "-x".to_string(),
        format!("http://127.0.0.1:{port}"),
        "--max-time".to_string(),
        timeout.to_string(),
        url,
    ];
    let (_rc, o) = run_cmd(&cmd, timeout.saturating_add(5));
    parse_curl_speed(&o)
        .map(|(mb, bps, _code)| (mb, bps))
        .unwrap_or((0.0, 0.0))
}

/// 结束 bench 子进程：先 SIGTERM 等 5 秒，超时再 SIGKILL。
fn stop_child(child: &mut Child) {
    let pid = child.id();
    let _ = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 用临时 bench 配置启动一次单节点实例，测 `rounds` 次取中位数（MB/s）。
/// 返回 `(None, 错误输出)` 表示配置校验或实例启动失败。
fn bench_once(
    paths: &Paths,
    cfg: &Value,
    node: &Value,
    up_mbps: u32,
    down_mbps: u32,
    port: u16,
    size_mb: usize,
    rounds: usize,
) -> (Option<f64>, String) {
    let core = core_path(paths, cfg);
    let dir = paths.runtime_dir().join("bench");
    if let Err(e) = fs::create_dir_all(&dir) {
        return (None, format!("创建 bench 目录失败：{e}"));
    }
    let cf = dir.join("config.json");
    let text = json_pretty(&bench_config(cfg, node, up_mbps, down_mbps, port));
    if let Err(e) = atomic_write(&cf, text.as_bytes(), 0o600) {
        return (None, format!("写入 bench 配置失败：{e}"));
    }
    let argv = vec![
        core.to_string_lossy().to_string(),
        "check".to_string(),
        "-c".to_string(),
        cf.to_string_lossy().to_string(),
    ];
    let (rc, o) = run_cmd(&argv, 15);
    if rc != 0 {
        return (None, o.trim().to_string());
    }
    let log_path = dir.join("bench.log");
    let log = match OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        Ok(f) => f,
        Err(e) => return (None, format!("打开 bench 日志失败：{e}")),
    };
    let log_err = match log.try_clone() {
        Ok(f) => f,
        Err(e) => return (None, format!("复制 bench 日志句柄失败：{e}")),
    };
    let mut child = match Command::new(&core)
        .arg("run")
        .arg("-c")
        .arg(&cf)
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .process_group(0)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (None, format!("启动 bench 实例失败：{e}")),
    };
    let outcome = (|| {
        if !proc::wait_port(port, Duration::from_secs(8)) {
            return (None, "bench 实例未监听".to_string());
        }
        let mut vals = Vec::new();
        let bytes = size_mb.saturating_mul(1_000_000);
        for _ in 0..rounds {
            vals.push(curl_speed(port, bytes, 25).0);
        }
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mb = if vals.is_empty() {
            0.0
        } else {
            vals[vals.len() / 2]
        };
        (Some(mb), String::new())
    })();
    stop_child(&mut child);
    outcome
}

// --------------------------------------------------------------------------- 命令实现

/// `proxyctl test [node...] [--json]`：通过 Clash API 测节点延迟。
pub fn cmd_test(paths: &Paths, args: &TestArgs) -> i32 {
    let cfg = match load_cfg(paths, false) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    if proc::running_pid(paths, &SystemRunner).is_none() {
        return die("内核未运行，先 proxyctl up");
    }
    let names: Vec<String> = if !args.nodes.is_empty() {
        args.nodes.clone()
    } else {
        enabled_nodes(&cfg)
            .into_iter()
            .filter_map(|n| n.get("name").and_then(Value::as_str).map(|s| s.to_string()))
            .collect()
    };
    let mut res = Map::new();
    if !args.json {
        // 口径说明：这是「经代理完整握手」到 gstatic 的总耗时，= QUIC/TCP 握手 + TLS +
        // HTTP 请求 ≈ 3×RTT。洛杉矶 130ms 的 RTT 在这里就是 ~400ms，别当成节点 RTT 看。
        out("延迟测试（gstatic 204，经代理完整握手 ≈ 3×RTT）：");
    }
    for nm in names {
        let t0 = Instant::now();
        let d = clash::delay_test(paths, &nm, None, 6);
        res.insert(
            nm.clone(),
            match d {
                Some(v) => json!(v),
                None => Value::Null,
            },
        );
        if args.json {
            continue;
        }
        match d {
            Some(v) if v > 0 => out(&format!("  {nm:<12} {v:>5} ms")),
            _ => out(&format!(
                "  {nm:<12} 失败/超时  ({:.1}s)",
                t0.elapsed().as_secs_f64()
            )),
        }
    }
    if args.json {
        // 单行输出：watchdog 的 probe_node_delay 只解析 stdout 最后一行。
        out(&json_line(&json!({"delays": res})));
    }
    0
}

/// 切换当前节点（更新 active 并热切 selector），供 `speed <node>` 使用。
fn switch_to(paths: &Paths, cfg: &mut Value, name: &str) -> i32 {
    let node = match node_by_name(cfg, name) {
        Some(n) => n,
        None => return die(&format!("没有这个节点：{name}")),
    };
    if truthy(node.get("disabled")) {
        return die(&format!("节点已停用：{name}"));
    }
    if let Err(e) = clash::switch_proxy(paths, "proxy", name, None) {
        return die(&format!("切换节点失败：{e}"));
    }
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert("active".to_string(), json!(name));
    }
    if let Err(e) = save_cfg(paths, cfg) {
        return die(&e.to_string());
    }
    0
}

/// `proxyctl speed [node] [--mb N] [--parallel N] [--rounds N] [--timeout S]`。
pub fn cmd_speed(paths: &Paths, args: &SpeedArgs) -> i32 {
    let mut cfg = match load_cfg(paths, false) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    if proc::running_pid(paths, &SystemRunner).is_none() {
        return die("内核未运行，先 proxyctl up");
    }
    if let Some(node) = args.node.as_deref().filter(|s| !s.is_empty()) {
        let rc = switch_to(paths, &mut cfg, node);
        if rc != 0 {
            return rc;
        }
    }
    let cur = clash::api_get(paths, "/proxies/proxy", None, 6, None)
        .ok()
        .and_then(|d| {
            d.get("now")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "?".to_string());
    let port = eff_port(paths, &cfg);
    info(&format!(
        "当前出口 {cur}，测试 {} MB × {} 并发",
        args.mb, args.parallel
    ));
    if args.parallel <= 1 {
        let bytes = args.mb.saturating_mul(1_000_000);
        let speeds: Vec<f64> = (0..args.rounds)
            .map(|_| curl_speed(port, bytes, args.timeout).0)
            .collect();
        let best = speeds.iter().cloned().fold(0.0_f64, f64::max);
        let list = speeds
            .iter()
            .map(|s| format!("{s:.2}"))
            .collect::<Vec<_>>()
            .join(", ");
        out(&format!("  单连接：{best:.2} MB/s  （{list} MB/s）"));
    } else {
        let base = args.mb.saturating_mul(1_000_000);
        let timeout = args.timeout;
        let parallel = args.parallel;
        let t0 = Instant::now();
        let results: Vec<f64> = thread::scope(|scope| {
            let handles: Vec<_> = (0..parallel)
                .map(|i| {
                    scope.spawn(move || {
                        // 没有 rand 依赖：用确定性抖动避免每个并发请求字节数完全相同。
                        let jitter = (i * 137) % 997 + 1;
                        curl_speed(port, base.saturating_add(jitter), timeout).0
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(0.0))
                .collect()
        });
        let el = t0.elapsed().as_secs_f64();
        let tot: f64 = results.iter().sum();
        let mean = tot / (results.len().max(1) as f64);
        out(&format!(
            "  {} 并发合计：{tot:.2} MB/s  （单流均值 {mean:.2} MB/s，耗时 {el:.1}s）",
            args.parallel
        ));
    }
    0
}

fn round2(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 100.0).round() / 100.0
}

/// `proxyctl tune [node] [--quick] [--size MB] [--rounds N] [--dry-run]`。
pub fn cmd_tune(paths: &Paths, args: &TuneArgs) -> i32 {
    let mut cfg = match load_cfg(paths, false) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    let node_name = match args.node.as_deref().filter(|s| !s.is_empty()) {
        Some(name) => {
            if node_by_name(&cfg, name).is_none() {
                return die("没有这个节点");
            }
            name.to_string()
        }
        None => match active_node(paths, &cfg)
            .and_then(|n| n.get("name").and_then(Value::as_str))
        {
            Some(name) => name.to_string(),
            None => return die("没有这个节点"),
        },
    };
    let node = match node_by_name(&cfg, &node_name) {
        Some(n) => n.clone(),
        None => return die("没有这个节点"),
    };
    if node.get("type").and_then(Value::as_str) != Some("hysteria2") {
        return die("tune 目前只支持 hysteria2（Brutal 带宽声明才有这个问题）");
    }
    if proc::running_pid(paths, &SystemRunner).is_some() {
        warn("主实例在运行，测速期间会共用链路；建议先 proxyctl down");
    }
    let port = eff_port(paths, &cfg).saturating_add(100);
    let ladder: &[(u32, u32)] = if args.quick {
        QUICK_LADDER
    } else {
        BENCH_LADDER
    };
    let name = node
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let server = node
        .get("server")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    out(&format!(
        "自动调参 {name}（{server}）—— 每个档位单连接 {} MB × {} 次",
        args.size, args.rounds
    ));
    let mut results: Vec<(u32, f64)> = Vec::new();
    let mut zeros = 0usize;
    for &(up, down) in ladder {
        let v = up;
        let (mb_opt, e) = bench_once(
            paths, &cfg, &node, up, down, port, args.size, args.rounds,
        );
        match mb_opt {
            None => {
                err_msg(&format!("  {v:>5} Mbps  {e}"));
                zeros += 1;
            }
            Some(mb) => {
                results.push((v, mb));
                let bar_len = if mb.is_finite() && mb > 0.0 {
                    ((mb * 8.0) as usize).min(4096)
                } else {
                    0
                };
                let bar = "█".repeat(bar_len);
                out(&format!("  {v:>5} Mbps  {mb:5.2} MB/s {bar}"));
                zeros = if mb < 0.05 { zeros + 1 } else { 0 };
            }
        }
        if zeros >= 2 && results.is_empty() {
            return die("连续两次零吞吐，节点可能不可用，已中止（避免拖垮本机 UDP 状态）");
        }
    }
    if results.is_empty() {
        return die("没有测出任何有效数据");
    }
    let (best, best_mb) = results.iter().fold(results[0], |acc, &cur| {
        if cur.1 > acc.1 {
            cur
        } else {
            acc
        }
    });
    out(&format!("\n最优声明：{best} Mbps（{best_mb:.2} MB/s）"));
    if args.dry_run {
        info("--dry-run，未写回");
        return 0;
    }
    if let Some(nodes) = cfg.get_mut("nodes").and_then(Value::as_array_mut) {
        if let Some(n) = nodes.iter_mut().find(|n| {
            n.get("name").and_then(Value::as_str) == Some(node_name.as_str())
        }) {
            if let Some(obj) = n.as_object_mut() {
                obj.insert("up_mbps".to_string(), json!(best));
                obj.insert("down_mbps".to_string(), json!(best));
                let mut ladder_map = Map::new();
                for (k, v) in &results {
                    ladder_map.insert(k.to_string(), json!(round2(*v)));
                }
                let tuned = json!({
                    "at": Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
                    "measured_mb_s": round2(best_mb),
                    "ladder": Value::Object(ladder_map),
                });
                obj.insert("tuned".to_string(), tuned);
            }
        }
    }
    if let Err(e) = save_cfg(paths, &cfg) {
        return die(&e.to_string());
    }
    ok(&format!(
        "已写回 nodes.json：{name} up/down_mbps = {best}"
    ));
    info("提示：Brutal 按声明值发送，这是硬上限；线路变好后重跑 tune 即可");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn sample_node() -> Value {
        json!({
            "name": "node-a",
            "type": "hysteria2",
            "server": "203.0.113.10",
            "port": 443,
            "password": "pw",
            "sni": "example.com",
            "up_mbps": 20,
            "down_mbps": 20,
            "obfs": "salamander",
            "obfs_password": "op",
            "hop_interval": 30,
            "server_ports": ["20000:50000"]
        })
    }

    fn sample_cfg() -> Value {
        json!({
            "client": {
                "bootstrap_dns": "https://doh.pub/dns-query",
                "mixed_port": 10808,
                "api_port": 10813
            },
            "nodes": [sample_node()],
            "active": "node-a"
        })
    }

    fn setup_root() -> (tempfile::TempDir, Paths) {
        let td = tempfile::tempdir().unwrap();
        let paths = Paths::new(td.path());
        fs::create_dir_all(paths.runtime_dir()).unwrap();
        (td, paths)
    }

    #[test]
    fn parse_curl_speed_accepts_http_200() {
        assert_eq!(
            parse_curl_speed("1250000 200"),
            Some((1.25, 1250000.0, 200))
        );
        assert_eq!(
            parse_curl_speed("  2500000 200\n"),
            Some((2.5, 2500000.0, 200))
        );
        assert_eq!(parse_curl_speed("0 200"), Some((0.0, 0.0, 200)));
        assert_eq!(
            parse_curl_speed("speed=123456 200 trailing"),
            None
        );
    }

    #[test]
    fn parse_curl_speed_rejects_failures() {
        assert_eq!(parse_curl_speed(""), None);
        assert_eq!(parse_curl_speed("1250000"), None);
        assert_eq!(parse_curl_speed("1250000 404"), None);
        assert_eq!(parse_curl_speed("0 000"), None);
        assert_eq!(parse_curl_speed("notanumber 200"), None);
        assert_eq!(parse_curl_speed("-5 200"), None);
        assert_eq!(parse_curl_speed("NaN 200"), None);
        assert_eq!(parse_curl_speed("inf 200"), None);
    }

    #[test]
    fn bench_config_has_expected_shape_and_overrides_node() {
        let cfg = sample_cfg();
        let out = bench_config(&cfg, &cfg["nodes"][0], 50, 20, 10908);
        assert_eq!(out["log"], json!({"level": "error", "timestamp": true}));
        assert_eq!(
            out["dns"]["servers"][0],
            json!({
                "type": "https",
                "tag": "bootstrap",
                "server": "doh.pub",
                "path": "/dns-query",
                "domain_resolver": "hosts"
            })
        );
        assert_eq!(out["dns"]["servers"][1]["type"], "hosts");
        assert_eq!(out["dns"]["servers"][1]["tag"], "hosts");
        assert!(out["dns"]["servers"][1]["predefined"]
            .get("doh.pub")
            .is_some());
        assert_eq!(out["dns"]["rules"], json!([]));
        assert_eq!(out["dns"]["final"], "bootstrap");
        assert_eq!(out["dns"]["independent_cache"], true);
        assert_eq!(
            out["inbounds"],
            json!([{
                "type": "mixed",
                "tag": "bench",
                "listen": "127.0.0.1",
                "listen_port": 10908
            }])
        );
        let o = &out["outbounds"][0];
        assert_eq!(o["type"], "hysteria2");
        assert_eq!(o["tag"], "bench");
        assert_eq!(o["server"], "203.0.113.10");
        assert_eq!(o["server_port"], 443);
        assert_eq!(o["up_mbps"], 50);
        assert_eq!(o["down_mbps"], 20);
        assert_eq!(o["tls"]["server_name"], "example.com");
        assert_eq!(o["obfs"]["type"], "salamander");
        assert_eq!(o["obfs"]["password"], "op");
        assert_eq!(o["hop_interval"], "30s");
        assert_eq!(o["server_ports"], json!(["20000:50000"]));
        assert_eq!(
            out["outbounds"][1],
            json!({"type": "direct", "tag": "direct"})
        );
        assert_eq!(
            out["route"]["default_domain_resolver"],
            json!({"server": "bootstrap"})
        );
        assert_eq!(out["route"]["final"], "bench");
        assert_eq!(
            out["route"]["rules"],
            json!([
                {"action": "sniff"},
                {"protocol": ["dns"], "action": "hijack-dns"}
            ])
        );
    }

    #[test]
    fn bench_config_bootstrap_dns_path_defaults_and_custom() {
        let mut cfg = sample_cfg();
        cfg["client"]["bootstrap_dns"] = json!("https://dns.google");
        let out = bench_config(&cfg, &cfg["nodes"][0], 10, 10, 1000);
        assert_eq!(out["dns"]["servers"][0]["server"], "dns.google");
        assert_eq!(out["dns"]["servers"][0]["path"], "/dns-query");

        cfg["client"]["bootstrap_dns"] = json!("https://[2606:4700::1111]:8443/custom?x=1");
        let out = bench_config(&cfg, &cfg["nodes"][0], 10, 10, 1000);
        assert_eq!(out["dns"]["servers"][0]["server"], "2606:4700::1111");
        assert_eq!(out["dns"]["servers"][0]["path"], "/custom");
    }

    #[test]
    fn bench_ladder_is_symmetric_and_descending() {
        assert_eq!(BENCH_LADDER.len(), 10);
        assert_eq!(BENCH_LADDER[0], (1000, 1000));
        assert_eq!(BENCH_LADDER[9], (10, 10));
        assert!(BENCH_LADDER.iter().all(|(u, d)| u == d));
        assert!(BENCH_LADDER.windows(2).all(|w| w[0].0 > w[1].0));
        assert_eq!(QUICK_LADDER.len(), 8);
        assert_eq!(QUICK_LADDER[0], (1000, 1000));
        assert_eq!(QUICK_LADDER[7], (20, 20));
    }

    #[test]
    fn cmd_test_and_speed_require_running_core() {
        let (_td, paths) = setup_root();
        fs::write(paths.nodes_json(), json_pretty(&sample_cfg())).unwrap();
        let rc = cmd_test(
            &paths,
            &TestArgs {
                nodes: vec![],
                json: true,
            },
        );
        assert_eq!(rc, 1);
        let rc = cmd_speed(
            &paths,
            &SpeedArgs {
                node: None,
                mb: 1,
                parallel: 1,
                rounds: 1,
                timeout: 1,
            },
        );
        assert_eq!(rc, 1);
    }

    #[test]
    fn cmd_tune_rejects_missing_or_non_hysteria2_node() {
        let (_td, paths) = setup_root();
        let mut cfg = sample_cfg();
        cfg["nodes"] = json!([{
            "name": "vless",
            "type": "vless",
            "server": "203.0.113.1",
            "port": 443,
            "uuid": "u"
        }]);
        cfg["active"] = json!("vless");
        fs::write(paths.nodes_json(), json_pretty(&cfg)).unwrap();
        let args = |node: Option<String>| TuneArgs {
            node,
            quick: true,
            size: 1,
            rounds: 1,
            dry_run: true,
        };
        assert_eq!(cmd_tune(&paths, &args(Some("nope".to_string()))), 1);
        assert_eq!(cmd_tune(&paths, &args(Some("vless".to_string()))), 1);
        assert_eq!(cmd_tune(&paths, &args(None)), 1);
    }

    #[test]
    fn cmd_tune_aborts_after_two_zero_throughput_failures() {
        let (td, paths) = setup_root();
        let core = td.path().join("fake-core.sh");
        fs::write(
            &core,
            "#!/bin/sh\nif [ \"$1\" = \"check\" ]; then\n  echo \"bad config\"\n  exit 1\nfi\nexit 0\n",
        )
        .unwrap();
        let mut perms = fs::metadata(&core).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&core, perms).unwrap();

        let mut cfg = sample_cfg();
        cfg["core"] = json!({"path": core.to_string_lossy()});
        fs::write(paths.nodes_json(), json_pretty(&cfg)).unwrap();
        let rc = cmd_tune(
            &paths,
            &TuneArgs {
                node: None,
                quick: true,
                size: 1,
                rounds: 1,
                dry_run: true,
            },
        );
        assert_eq!(rc, 1);
        // bench 配置已写出；nodes.json 未被修改（dry-run / 失败都不写回）。
        assert!(paths.runtime_dir().join("bench").join("config.json").exists());
        let saved = load_cfg(&paths, false).unwrap();
        assert_eq!(saved["nodes"][0]["up_mbps"], 20);
        assert_eq!(saved["nodes"][0]["down_mbps"], 20);
        assert!(saved["nodes"][0].get("tuned").is_none());
    }

    #[test]
    fn cmd_tune_dry_run_success_does_not_write_back() {
        let (td, paths) = setup_root();
        let core = td.path().join("fake-core.sh");
        fs::write(
            &core,
            "#!/bin/sh\nif [ \"$1\" = \"check\" ]; then\n  exit 0\nfi\nexec sleep 30\n",
        )
        .unwrap();
        let mut perms = fs::metadata(&core).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&core, perms).unwrap();

        // 预先占住 bench 端口，让 wait_port 立即通过；rounds=0 不调用 curl。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bench_port = listener.local_addr().unwrap().port();
        let mut cfg = sample_cfg();
        cfg["core"] = json!({"path": core.to_string_lossy()});
        cfg["client"]["mixed_port"] = json!(bench_port.saturating_sub(100));
        fs::write(paths.nodes_json(), json_pretty(&cfg)).unwrap();

        let rc = cmd_tune(
            &paths,
            &TuneArgs {
                node: None,
                quick: true,
                size: 1,
                rounds: 0,
                dry_run: true,
            },
        );
        assert_eq!(rc, 0);
        let written = fs::read_to_string(paths.runtime_dir().join("bench").join("config.json"))
            .unwrap();
        let written: Value = serde_json::from_str(&written).unwrap();
        assert_eq!(written["inbounds"][0]["listen_port"], bench_port);
        let saved = load_cfg(&paths, false).unwrap();
        assert_eq!(saved["nodes"][0]["up_mbps"], 20);
        assert_eq!(saved["nodes"][0]["down_mbps"], 20);
        assert!(saved["nodes"][0].get("tuned").is_none());
        drop(listener);
    }
}
