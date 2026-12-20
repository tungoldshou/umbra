//! TUN 接口与系统 DNS 接管/还原。
//!
//! 对应 Python 版 `proxyctl` 的 `tun_iface`、`tun_dns_addr`、`utun_ready`、
//! `dns_override_on`、`dns_override_off`、`dns_misconfigured`。
//!
//! 安全不变量（与 `tests/test_tun.py` 对齐）：
//! * F1：DNS 备份文件权限必须是 `0644`，即使已存在且是 `0600` 也要无条件 chmod，
//!   让普通用户在 root 启动的 TUN 之后仍能读备份、跑 `dns off` 自救；
//! * F6：DNS 已经指向 TUN 地址时，备份里记为空列表而不是 TUN 地址，避免以后还原
//!   把整机永久写死到死 TUN；
//! * F4：还原任一网卡失败时保留备份文件，全部成功才删除；
//! * F10：`dns_override_on` 必须校验 `networksetup` 返回码，失败返回错误并保留备份。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proxyctl_core::io_utils;
use proxyctl_core::Paths;
use serde_json::{json, Map, Value};

use crate::platform::{have_root, has_cmd, linux_links, platform_os, CmdRunner};
use crate::proc::running_pid;
use crate::sysproxy::{network_services, network_services_for};

/// TUN 接口名：macOS `utun9`，Linux `proxyctl-tun`。
pub fn tun_iface() -> &'static str {
    if platform_os() == "darwin" {
        "utun9"
    } else {
        "proxyctl-tun"
    }
}

/// TUN 内 DNS 地址：默认 `172.19.0.2`（`172.19.0.1/30` 是 utun9 自身地址，本机内核
/// 本地投递，sing-box 看不到；`172.19.0.2` 才走 on-link 进入 TUN 被 hijack-dns 接管）。
pub fn tun_dns_addr(cfg: &Value) -> String {
    cfg.pointer("/client/tun/dns_addr")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("172.19.0.2")
        .to_string()
}

/// 配置里是否启用了 TUN。
pub fn tun_configured(cfg: &Value) -> bool {
    cfg.pointer("/client/tun/enabled")
        .map(|v| match v {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
            Value::String(s) => !s.is_empty(),
            _ => false,
        })
        .unwrap_or(false)
}

/// TUN 是否真的在跑：内核在运行 + 接口存在 + 有 v4 地址 `172.19.0.1`。
pub fn utun_ready(paths: &Paths, runner: &dyn CmdRunner, iface: Option<&str>) -> bool {
    let iface = iface.unwrap_or_else(|| tun_iface());
    if running_pid(paths, runner).is_none() {
        return false;
    }
    let res = runner.sh(&["ifconfig", iface], Duration::from_secs(5));
    res.rc == 0 && res.combined().contains("inet 172.19.0.1")
}

/// 读取当前 DNS 备份内容（不存在/损坏返回 `None`）。
pub fn dns_state(paths: &Paths) -> Option<Value> {
    let text = fs::read_to_string(paths.dns_backup()).ok()?;
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => Some(v),
        _ => None,
    }
}

fn chmod_0644(path: &Path) {
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
}

fn write_json_0644(path: &Path, value: &Value) -> std::result::Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    io_utils::atomic_write(path, text.as_bytes(), 0o644).map_err(|e| e.to_string())?;
    // 确保最终权限是 0644（atomic_write 已按 0644 创建，这里再兜底一次）。
    chmod_0644(path);
    Ok(())
}

fn quarantine_corrupt_dns(path: &Path, err: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dns_backup.json".to_string());
    let bak = path.with_file_name(format!("{name}.corrupt-{ts}"));
    let mut where_ = path.to_path_buf();
    if fs::rename(path, &bak).is_ok() {
        where_ = bak;
    }
    eprintln!(
        "! DNS 备份损坏（{err}）：{}\n  无法还原你原来的自定义 DNS（只能清成 DHCP）；需要的话请手动设置",
        where_.display()
    );
}

// --------------------------------------------------------------------------- macOS 实现

/// macOS：把每个网络服务的 DNS 指向 TUN 地址（首次写入 0644 备份）。
pub fn dns_override_on_macos(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
) -> std::result::Result<(), String> {
    let addr = tun_dns_addr(cfg);
    let backup = paths.dns_backup();
    let services = network_services_for("darwin", runner);
    if !backup.exists() {
        let mut state = Map::new();
        for s in &services {
            let res = runner.sh(
                &["networksetup", "-getdnsservers", s],
                Duration::from_secs(10),
            );
            let vals: Vec<String> = res
                .combined()
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty() && !l.contains("aren't any DNS Servers"))
                .collect();
            // F6 防投毒：DNS 已经等于 TUN 地址说明它本就是虚的（备份丢了/上次没还原干净），
            // 记成“原始值”会让以后的 down 把整机永久写死到死 TUN 上。
            let saved = if vals.iter().any(|v| v == &addr) {
                Vec::new()
            } else {
                vals
            };
            state.insert(s.clone(), json!(saved));
        }
        write_json_0644(&backup, &Value::Object(state))?;
    }
    // F1：0644 必须无条件执行。root 起的 TUN 之后，普通用户要能读备份才能跑 dns off 救整机。
    chmod_0644(&backup);

    let mut failed: Vec<String> = Vec::new();
    for s in &services {
        let res = runner.sh(
            &["networksetup", "-setdnsservers", s, &addr],
            Duration::from_secs(15),
        );
        if res.rc != 0 {
            failed.push(s.clone());
        }
    }
    if !failed.is_empty() {
        // F10：失败必须报错并保留备份。
        return Err(format!(
            "DNS 设置失败：{}\n  备份已保留在 {}，修好后重试：sudo proxyctl dns on",
            failed.join(", "),
            backup.display()
        ));
    }
    println!("✔ 系统 DNS → TUN {addr}（查询由内核经代理 DoH 发出，不再泄漏给运营商）");
    Ok(())
}

/// macOS：按备份还原每个网络服务的 DNS；部分失败时保留备份。
pub fn dns_override_off_macos(
    paths: &Paths,
    runner: &dyn CmdRunner,
    quiet: bool,
) -> std::result::Result<(), String> {
    let backup = paths.dns_backup();
    if !backup.exists() {
        if !quiet {
            println!("· 系统 DNS 未被本工具改过，无需还原");
        }
        return Ok(());
    }
    chmod_0644(&backup);
    let state: Value = match fs::read_to_string(&backup) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                quarantine_corrupt_dns(&backup, "备份不是 JSON 对象");
                json!({})
            }
            Err(e) => {
                quarantine_corrupt_dns(&backup, &e.to_string());
                json!({})
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(format!(
                "读不到 DNS 备份 {}（属主 root 且无法 chmod）\n  请用：sudo proxyctl dns off",
                backup.display()
            ));
        }
        Err(e) => {
            quarantine_corrupt_dns(&backup, &e.to_string());
            json!({})
        }
    };
    let mut failed: Vec<String> = Vec::new();
    for s in network_services_for("darwin", runner) {
        let servers: Vec<String> = state
            .get(&s)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .filter(|x| !x.is_empty())
                    .map(|x| x.to_string())
                    .collect()
            })
            .unwrap_or_default();
        let mut argv: Vec<String> = vec![
            "networksetup".to_string(),
            "-setdnsservers".to_string(),
            s.clone(),
        ];
        if servers.is_empty() {
            argv.push("Empty".to_string());
        } else {
            argv.extend(servers);
        }
        let res = runner.run_cmd(&argv, Duration::from_secs(15));
        if res.rc != 0 {
            failed.push(s);
        }
    }
    if !failed.is_empty() {
        // F4：不能删备份，删了就永久丢失用户原有的自定义 DNS。
        eprintln!(
            "! DNS 未完全还原：{}（备份保留在 {}）",
            failed.join(", "),
            backup.display()
        );
        if !quiet {
            println!("· 稍后可重试：proxyctl dns off");
        }
        return Err(format!("DNS 未完全还原：{}", failed.join(", ")));
    }
    let _ = fs::remove_file(&backup);
    if !quiet {
        println!("✔ 系统 DNS 已还原");
    }
    Ok(())
}

/// macOS：返回 DNS 没有指向 TUN 地址的网络服务列表。
pub fn dns_misconfigured_macos(
    cfg: &Value,
    runner: &dyn CmdRunner,
) -> Vec<String> {
    let addr = tun_dns_addr(cfg);
    let mut bad = Vec::new();
    for s in network_services_for("darwin", runner) {
        let res = runner.sh(
            &["networksetup", "-getdnsservers", &s],
            Duration::from_secs(10),
        );
        if !res.combined().contains(&addr) {
            bad.push(s);
        }
    }
    bad
}

// --------------------------------------------------------------------------- Linux 实现

/// Linux DNS 接管实现：`resolvectl` / `resolvconf` / `none`。
pub fn linux_dns_impl(runner: &dyn CmdRunner) -> &'static str {
    if has_cmd("resolvectl")
        && runner
            .sh(&["resolvectl", "status"], Duration::from_secs(8))
            .rc
            == 0
    {
        return "resolvectl";
    }
    if Path::new("/etc/resolv.conf").exists() && have_root() {
        return "resolvconf";
    }
    "none"
}

fn parse_resolvectl_dns(text: &str) -> Vec<String> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\):\s*(.*)$").unwrap());
    let mut vals = Vec::new();
    for line in text.lines() {
        if let Some(c) = re.captures(line) {
            for tok in c[1].split_whitespace() {
                if !tok.is_empty() && !tok.contains('(') {
                    vals.push(tok.to_string());
                }
            }
        }
    }
    vals
}

fn linux_dns_state(runner: &dyn CmdRunner) -> Value {
    let mut st = Map::new();
    match linux_dns_impl(runner) {
        "resolvectl" => {
            for (name, _) in linux_links(runner) {
                let res = runner.sh(
                    &["resolvectl", "dns", &name],
                    Duration::from_secs(8),
                );
                let vals = if res.rc == 0 {
                    parse_resolvectl_dns(&res.combined())
                } else {
                    Vec::new()
                };
                st.insert(name, json!(vals));
            }
        }
        "resolvconf" => {
            let text = fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
            st.insert("__resolv_conf__".to_string(), json!(text));
        }
        _ => {}
    }
    Value::Object(st)
}

fn linux_dns_set(runner: &dyn CmdRunner, addr: &str) -> Vec<String> {
    let mut failed = Vec::new();
    match linux_dns_impl(runner) {
        "resolvectl" => {
            for (name, _) in linux_links(runner) {
                let res = runner.sh(
                    &["resolvectl", "dns", &name, addr],
                    Duration::from_secs(15),
                );
                if res.rc != 0 {
                    failed.push(name);
                }
            }
        }
        "resolvconf" => {
            if let Err(e) = io_utils::atomic_write(
                Path::new("/etc/resolv.conf"),
                format!("nameserver {addr}\n").as_bytes(),
                0o644,
            ) {
                failed.push(format!("resolv.conf: {e}"));
            }
        }
        _ => failed.push("（没有可用的 DNS 接管方式）".to_string()),
    }
    failed
}

fn linux_dns_restore(runner: &dyn CmdRunner, state: &Value) -> Vec<String> {
    let mut failed = Vec::new();
    match linux_dns_impl(runner) {
        "resolvectl" => {
            for (name, _) in linux_links(runner) {
                let want: Vec<String> = state
                    .get(&name)
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .map(|s| s.to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                let res = if !want.is_empty() {
                    let mut argv: Vec<String> = vec![
                        "resolvectl".to_string(),
                        "dns".to_string(),
                        name.clone(),
                    ];
                    argv.extend(want);
                    runner.run_cmd(&argv, Duration::from_secs(15))
                } else {
                    runner.sh(
                        &["resolvectl", "revert", &name],
                        Duration::from_secs(15),
                    )
                };
                if res.rc != 0 {
                    failed.push(name);
                }
            }
        }
        "resolvconf" => {
            if let Some(orig) = state
                .get("__resolv_conf__")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                if let Err(e) = io_utils::atomic_write(
                    Path::new("/etc/resolv.conf"),
                    orig.as_bytes(),
                    0o644,
                ) {
                    failed.push(format!("resolv.conf: {e}"));
                }
            }
        }
        _ => {}
    }
    failed
}

/// Linux：把每块网卡的 DNS 指向 TUN 地址（首次写入 0644 备份）。
pub fn dns_override_on_linux(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
) -> std::result::Result<(), String> {
    let addr = tun_dns_addr(cfg);
    let backup = paths.dns_backup();
    if !backup.exists() {
        let state = linux_dns_state(runner);
        let text = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
        io_utils::atomic_write(&backup, text.as_bytes(), 0o644)
            .map_err(|e| e.to_string())?;
        io_utils::handback(&backup);
    }
    chmod_0644(&backup);
    let failed = linux_dns_set(runner, &addr);
    if !failed.is_empty() {
        return Err(format!(
            "DNS 设置失败：{}\n  Linux 上需要 root 或 polkit 授权才能改 per-link DNS\n  备份已保留在 {}，修好后重试：sudo proxyctl dns on",
            failed.join(", "),
            backup.display()
        ));
    }
    println!("✔ 系统 DNS → TUN {addr}（查询由内核经代理 DoH 发出，不再泄漏给运营商）");
    Ok(())
}

/// Linux：按备份还原 per-link DNS / resolv.conf；部分失败保留备份。
pub fn dns_override_off_linux(
    paths: &Paths,
    runner: &dyn CmdRunner,
    quiet: bool,
) -> std::result::Result<(), String> {
    let backup = paths.dns_backup();
    if !backup.exists() {
        if !quiet {
            println!("· 系统 DNS 未被本工具改过，无需还原");
        }
        return Ok(());
    }
    chmod_0644(&backup);
    let state: Value = match fs::read_to_string(&backup) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                quarantine_corrupt_dns(&backup, "备份不是 JSON 对象");
                json!({})
            }
            Err(e) => {
                quarantine_corrupt_dns(&backup, &e.to_string());
                json!({})
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(format!(
                "读不到 DNS 备份 {}（属主 root 且无法 chmod）\n  请用：sudo proxyctl dns off",
                backup.display()
            ));
        }
        Err(e) => {
            quarantine_corrupt_dns(&backup, &e.to_string());
            json!({})
        }
    };
    let failed = linux_dns_restore(runner, &state);
    if !failed.is_empty() {
        eprintln!(
            "! DNS 未完全还原：{}（备份保留在 {}）",
            failed.join(", "),
            backup.display()
        );
        if !quiet {
            println!("· 稍后可重试：proxyctl dns off");
        }
        return Err(format!("DNS 未完全还原：{}", failed.join(", ")));
    }
    let _ = fs::remove_file(&backup);
    if !quiet {
        println!("✔ 系统 DNS 已还原");
    }
    Ok(())
}

// --------------------------------------------------------------------------- 公共入口

/// 把系统 DNS 指向 TUN 地址。失败返回错误并保留备份。
pub fn dns_override_on(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
) -> std::result::Result<(), String> {
    if platform_os() == "linux" {
        dns_override_on_linux(cfg, paths, runner)
    } else {
        dns_override_on_macos(cfg, paths, runner)
    }
}

/// 还原系统 DNS。部分失败返回错误并保留备份。
pub fn dns_override_off(
    paths: &Paths,
    runner: &dyn CmdRunner,
    quiet: bool,
) -> std::result::Result<(), String> {
    if platform_os() == "linux" {
        dns_override_off_linux(paths, runner, quiet)
    } else {
        dns_override_off_macos(paths, runner, quiet)
    }
}

/// 返回 DNS 没指向 TUN 地址的网络服务列表。
pub fn dns_misconfigured(cfg: &Value, runner: &dyn CmdRunner) -> Vec<String> {
    if platform_os() == "linux" {
        let addr = tun_dns_addr(cfg);
        let mut bad = Vec::new();
        for s in network_services(runner) {
            let res = runner.sh(
                &["networksetup", "-getdnsservers", &s],
                Duration::from_secs(10),
            );
            if !res.combined().contains(&addr) {
                bad.push(s);
            }
        }
        bad
    } else {
        dns_misconfigured_macos(cfg, runner)
    }
}
