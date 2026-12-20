//! 代理看门狗：定时检查当前节点，挂了自动切到可用的；全挂了只告警，不刷新。
//!
//! 对应 Python 版 `watchdog.py`：
//! * 内核未运行 → 尝试启动（TUN 模式走 `sudo -n up --tun`，失败则 `dns off`）；
//! * 非 TUN 模式下系统代理被关闭 → 自动重新打开；
//! * 当前节点健康探测失败 → 按延迟选择候选节点（主力优先于 backup）逐个热切换并通知；
//! * 当前停留在 backup 节点且主力恢复 → 自动切回主力；
//! * 检测到期订阅 → 调用 `proxyctl sub update --all --quiet` 自动更新。
//!
//! 所有路径均通过 [`Paths`] 注入，测试使用临时目录隔离，不触碰真实宿主机。

use proxyctl_core::config::{truthy, value_to_i64, value_to_string};
use proxyctl_core::io_utils::{run_cmd, FileLock};
use proxyctl_core::Paths;
use serde_json::Value;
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

/// macOS 系统通知；失败静默忽略（quiet 时完全不发）。
pub fn notify(title: &str, message: &str, quiet: bool) {
    if quiet {
        return;
    }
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

/// 内核是否在运行：`proxyctl status` 返回 0 且输出含「内核运行中」。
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
        false,
    );
    notify(
        "订阅已更新",
        &format!("已更新 {} 个订阅", names.len()),
        quiet,
    );
    0
}

// --------------------------------------------------------------------------- 节点测速与候选选择

/// 通过 `proxyctl test <name> --json` 单测指定节点延迟，不切换当前出口。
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

// --------------------------------------------------------------------------- 主流程

/// `proxyctl watchdog` 主入口。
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

    let (active, nodes) = load_nodes(paths);
    if nodes.is_empty() {
        log(paths, "nodes.json 里没有可用节点", false);
        notify("代理看门狗", "nodes.json 里没有可用节点", args.quiet);
        return 1;
    }

    if !core_running(paths) {
        if tun_enabled(paths) {
            // TUN 内核必须 root 起；看门狗跑在普通用户下，只能试免密 sudo（通常没有）
            log(
                paths,
                "内核未运行且处于 TUN 模式 → 尝试 sudo -n up --tun",
                false,
            );
            run_cmd(
                &[
                    "sudo".to_string(),
                    "-n".to_string(),
                    cli.clone(),
                    "up".to_string(),
                    "--tun".to_string(),
                ],
                90,
            );
            sleep_secs(2);
            if !core_running(paths) {
                log(
                    paths,
                    "TUN 内核启动失败（需要密码）→ 请手动执行：sudo proxyctl up --tun",
                    false,
                );
                notify(
                    "代理看门狗",
                    "TUN 模式内核未运行，请手动执行：sudo proxyctl up --tun",
                    args.quiet,
                );
                // 别让整机 DNS 停在死掉的 TUN 上
                run_cmd(&[cli.clone(), "dns".to_string(), "off".to_string()], 30);
                return 1;
            }
        } else {
            log(paths, "内核未运行 → proxyctl up", false);
            run_cmd(&[cli.clone(), "up".to_string()], 60);
            sleep_secs(2);
            if !core_running(paths) {
                log(paths, "内核启动失败", false);
                notify("代理看门狗", "内核启动失败，代理不可用", args.quiet);
                return 1;
            }
        }
    }

    if sysproxy_offline(paths) == Some(true) {
        if tun_enabled(paths) {
            log(paths, "TUN 模式下系统代理本就该关闭，跳过自动开启", true);
        } else {
            log(paths, "检测到系统代理被关闭 → 重新打开", false);
            run_cmd(&[cli.clone(), "sysproxy".to_string(), "on".to_string()], 30);
        }
    }

    if tun_enabled(paths) && core_running(paths) {
        // 新插网卡/新 Wi-Fi/启用被禁服务后其 DNS 会回落到 DHCP/RDNSS → 泄漏静默复发
        let (rc, o) = run_cmd(&[cli.clone(), "dns".to_string(), "state".to_string()], 30);
        let lines: Vec<&str> = o
            .lines()
            .filter(|l| l.contains(':') && !l.trim().is_empty())
            .collect();
        if rc == 0 && !lines.is_empty() && !lines.iter().all(|l| l.contains("→ TUN")) {
            log(paths, "TUN 在跑但系统 DNS 没全指 TUN → 重新强制", false);
            let (rc2, o2) = run_cmd(&[cli.clone(), "dns".to_string(), "on".to_string()], 60);
            if rc2 != 0 {
                log(
                    paths,
                    &format!("DNS 重新强制失败：{}", truncate_chars(o2.trim(), 200)),
                    false,
                );
            }
        }
    }

    let (ok, target) = health(paths);
    let active_display = active.as_deref().unwrap_or("None");

    if ok {
        // 当前若停留在 backup=true 的应急节点，主力节点恢复后自动切回。
        let cur_node = nodes.iter().find(|n| {
            active
                .as_deref()
                .map(|a| node_name(n) == a)
                .unwrap_or(false)
        });
        if let Some(cur) = cur_node {
            if truthy(cur.get("backup")) {
                let primaries: Vec<Value> = nodes
                    .iter()
                    .filter(|n| !truthy(n.get("backup")))
                    .cloned()
                    .collect();
                for pri in primaries {
                    let pname = node_name(&pri);
                    if let Some(d) = probe_node_delay(paths, &pname) {
                        if args.dry_run {
                            log(
                                paths,
                                &format!(
                                    "[dry-run] 主力节点 {pname} 已恢复（{d} ms），将从备用 {active_display} 切回"
                                ),
                                false,
                            );
                            break;
                        }
                        let (good, sw_out) = switch(paths, &pname);
                        if good {
                            log(
                                paths,
                                &format!(
                                    "✅ 主力节点 {pname} 已恢复（{d} ms）→ 已从备用 {active_display} 自动切回"
                                ),
                                false,
                            );
                            notify(
                                "已自动切回主力节点",
                                &format!("{pname} 已恢复（{d} ms），退出备用 {active_display}"),
                                args.quiet,
                            );
                            update_due_subs(paths, args.quiet);
                            return 0;
                        }
                        log(
                            paths,
                            &format!("尝试切回主力 {pname} 失败：{sw_out}"),
                            false,
                        );
                    }
                }
            }
        }
        log(
            paths,
            &format!("当前节点 {active_display} 正常（{target}）"),
            false,
        );
        update_due_subs(paths, args.quiet);
        return 0;
    }

    // 故障切换顺序：优先尝试非 backup 节点，全部挂了才启用 backup 应急节点；
    // 在组内按实测延迟从低到高选择。
    let candidates = candidate_nodes(active.as_deref(), &nodes);
    log(
        paths,
        &format!("当前节点 {active_display} 无响应，开始找备用节点…"),
        false,
    );
    if args.dry_run {
        for n in &candidates {
            log(
                paths,
                &format!("  候选：{} ({})", node_name(n), node_desc(n)),
                false,
            );
        }
        return 0;
    }

    let mut delays: HashMap<String, Option<i64>> = HashMap::new();
    for n in &candidates {
        let name = node_name(n);
        let d = probe_node_delay(paths, &name);
        delays.insert(name, d);
    }
    let order = order_candidates_by_delay(active.as_deref(), &nodes, &delays);

    for n in &order {
        let name = node_name(n);
        let (good, out) = switch(paths, &name);
        if !good {
            log(paths, &format!("  切到 {name} 失败：{out}"), false);
            continue;
        }
        sleep_millis(400);
        let (alive, _) = health_with(paths, 1, 6);
        if alive {
            log(
                paths,
                &format!("✅ {active_display} 挂了 → 已自动切到 {name}"),
                false,
            );
            notify(
                "代理已自动切换",
                &format!("{active_display} 无响应 → 已切到 {name}"),
                args.quiet,
            );
            return 0;
        }
        log(paths, &format!("  {name} 探测失败，继续下一个"), false);
    }

    // 全部挂掉：上面的循环已经把配置切到了最后一个死节点，切回原节点，
    // 让「什么都没成功」时配置回到起点。
    log(paths, "❌ 所有节点均不可用", false);
    if let Some(active_name) = active.as_deref().filter(|s| !s.is_empty()) {
        let (good, out) = switch(paths, active_name);
        if good {
            log(paths, &format!("已切回原节点 {active_name}"), false);
        } else {
            log(
                paths,
                &format!("切回原节点 {active_name} 失败：{out}"),
                false,
            );
        }
    }
    notify(
        "代理全部不可用",
        "所有节点都探测失败，请检查 VPS 或手动切换",
        args.quiet,
    );
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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

        let calls: Arc<Mutex<Vec<(Vec<String>, u64)>>> = Arc::new(Mutex::new(Vec::new()));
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
}
