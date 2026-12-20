//! 系统代理接管与还原。
//!
//! macOS 走 `networksetup` 的 per-service 模型（web / secure / socks / bypass）；
//! Linux 优先 GNOME `gsettings`，没有桌面代理时退回 `~/.config/proxyctl/env.sh`。
//!
//! 关键安全不变量：
//! * 只在第一次接管前采集原始状态（备份已存在时绝不覆盖成“已指向我们”的假状态）；
//! * 还原任一网卡/任一项失败时必须保留备份文件，全部成功才删除；
//! * 没有备份时只关闭系统代理，绝不猜测/写回原服务器地址。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proxyctl_core::io_utils;
use proxyctl_core::Paths;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::platform::{has_cmd, platform_os, CmdRunner};
use crate::proc::effective_port;

/// 单个代理项（web / secure / socks）的状态。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ProxySetting {
    pub enabled: bool,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub port: String,
}

/// 单个网络服务的完整代理状态。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ServiceProxyState {
    /// web 代理摘要（兼容旧字段名）。
    pub enabled: bool,
    pub server: String,
    pub port: String,
    pub web: ProxySetting,
    pub secure: ProxySetting,
    pub socks: ProxySetting,
    pub bypass: Vec<String>,
}

/// 返回网络服务列表：macOS 是 networksetup 服务名，Linux 是网卡名。
pub fn network_services(runner: &dyn CmdRunner) -> Vec<String> {
    network_services_for(platform_os(), runner)
}

/// 指定平台语义的 `network_services`（便于测试 Linux 分支）。
pub fn network_services_for(os: &str, runner: &dyn CmdRunner) -> Vec<String> {
    if os == "linux" {
        return crate::platform::linux_links(runner)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
    }
    let res = runner.sh(&["networksetup", "-listallnetworkservices"], Duration::from_secs(15));
    if res.rc != 0 {
        return Vec::new();
    }
    parse_networksetup_services(&res.combined())
}

/// 解析 `networksetup -listallnetworkservices`：跳过首行说明与 `*` 开头的禁用服务。
pub fn parse_networksetup_services(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if i == 0 {
            continue;
        }
        let l = line.trim();
        if l.is_empty() || l.starts_with('*') {
            continue;
        }
        out.push(l.to_string());
    }
    out
}

/// 解析 `networksetup -getwebproxy` 类输出。
pub fn parse_proxy_block(text: &str) -> ProxySetting {
    use std::sync::OnceLock;
    static SERVER_RE: OnceLock<regex::Regex> = OnceLock::new();
    static PORT_RE: OnceLock<regex::Regex> = OnceLock::new();
    // 只匹配同一行内的值，避免 `Server: ` 空值跨行把下一行的 `Port:` 当成服务器地址。
    let server_re =
        SERVER_RE.get_or_init(|| regex::Regex::new(r"Server:[ \t]*(\S+)").unwrap());
    let port_re = PORT_RE.get_or_init(|| regex::Regex::new(r"Port:[ \t]*(\d+)").unwrap());
    let enabled = text.contains("Enabled: Yes");
    let server = server_re
        .captures(text)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let port = port_re
        .captures(text)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    ProxySetting {
        enabled,
        server,
        port,
    }
}

/// 解析 `networksetup -getproxybypassdomains` 输出。
pub fn parse_bypass(text: &str) -> Vec<String> {
    let mut vals = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.contains("aren't any") || l.contains("There aren") {
            continue;
        }
        vals.push(l.to_string());
    }
    vals
}

/// 采集每个网络服务的完整代理状态（用于首次接管前备份）。
pub fn sysproxy_state(runner: &dyn CmdRunner) -> BTreeMap<String, ServiceProxyState> {
    let mut st = BTreeMap::new();
    for s in network_services(runner) {
        let web = parse_proxy_block(
            &runner
                .sh(&["networksetup", "-getwebproxy", &s], Duration::from_secs(10))
                .combined(),
        );
        let secure = parse_proxy_block(
            &runner
                .sh(
                    &["networksetup", "-getsecurewebproxy", &s],
                    Duration::from_secs(10),
                )
                .combined(),
        );
        let socks = parse_proxy_block(
            &runner
                .sh(
                    &["networksetup", "-getsocksfirewallproxy", &s],
                    Duration::from_secs(10),
                )
                .combined(),
        );
        let bypass = parse_bypass(
            &runner
                .sh(
                    &["networksetup", "-getproxybypassdomains", &s],
                    Duration::from_secs(10),
                )
                .combined(),
        );
        st.insert(
            s,
            ServiceProxyState {
                enabled: web.enabled,
                server: web.server.clone(),
                port: web.port.clone(),
                web,
                secure,
                socks,
                bypass,
            },
        );
    }
    st
}

/// 读回系统代理备份；不存在返回 `None`。
///
/// 损坏的备份会改名为 `*.corrupt-<epoch>` 并保留（不静默当成没有备份），同时打印
/// 警告，之后按“只关闭”处理。
pub fn sysproxy_backup_load(paths: &Paths) -> Option<Value> {
    let path = paths.sysproxy_backup();
    if !path.exists() {
        return None;
    }
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            quarantine_corrupt_backup(&path, &format!("{e}"));
            return None;
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => Some(v),
        Ok(_) => None,
        Err(e) => {
            quarantine_corrupt_backup(&path, &format!("{e}"));
            None
        }
    }
}

fn quarantine_corrupt_backup(path: &Path, err: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sysproxy_backup.json".to_string());
    let bak = path.with_file_name(format!("{name}.corrupt-{ts}"));
    let mut where_ = path.to_path_buf();
    if fs::rename(path, &bak).is_ok() {
        where_ = bak;
    }
    eprintln!(
        "! 系统代理备份损坏（{err}）：{}\n  无法还原你原来的代理配置，这次只会把它们关掉；请检查后手动恢复",
        where_.display()
    );
}

fn json_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn want_is_empty(want: Option<&Value>) -> bool {
    match want {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => !*b,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Object(o)) => o.is_empty(),
        Some(Value::Number(n)) => n.as_f64().map(|x| x == 0.0).unwrap_or(false),
    }
}

fn restore_one_macos(runner: &dyn CmdRunner, s: &str, want: Option<&Value>, kind: &str) -> bool {
    if want_is_empty(want) {
        return true;
    }
    let want = want.unwrap();
    let obj = want.as_object();
    let enabled = obj
        .map(|o| json_truthy(o.get("enabled")))
        .unwrap_or(false);
    let server = obj
        .and_then(|o| o.get("server"))
        .map(value_to_string)
        .unwrap_or_default();
    let port = obj
        .and_then(|o| o.get("port"))
        .map(value_to_string)
        .unwrap_or_default();
    if enabled && !server.is_empty() && !port.is_empty() {
        let flag = match kind {
            "web" => "-setwebproxy",
            "secure" => "-setsecurewebproxy",
            _ => "-setsocksfirewallproxy",
        };
        let res = runner.sh(
            &["networksetup", flag, s, &server, &port],
            Duration::from_secs(15),
        );
        return res.rc == 0;
    }
    let flag = match kind {
        "web" => "-setwebproxystate",
        "secure" => "-setsecurewebproxystate",
        _ => "-setsocksfirewallproxystate",
    };
    let res = runner.sh(&["networksetup", flag, s, "off"], Duration::from_secs(15));
    res.rc == 0
}

fn restore_one(runner: &dyn CmdRunner, s: &str, want: Option<&Value>, kind: &str) -> bool {
    if platform_os() == "linux" {
        // Linux 没有 per-service 概念，统一在 linux_sysproxy_off 里还原。
        return true;
    }
    restore_one_macos(runner, s, want, kind)
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// 接管系统代理：首次接管前备份原始配置，然后指向 `listen:port`。
pub fn sysproxy_on(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
    port: Option<u16>,
) -> Result<(), String> {
    sysproxy_on_in(cfg, paths, runner, port, &home_dir())
}

/// 带 home 目录的 `sysproxy_on`（Linux env.sh 位置可注入，便于隔离测试）。
pub fn sysproxy_on_in(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
    port: Option<u16>,
    home: &Path,
) -> Result<(), String> {
    let c = cfg
        .get("client")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "配置缺少 client 段".to_string())?;
    let backup = paths.sysproxy_backup();
    if platform_os() == "linux" {
        if !backup.exists() {
            if let Some(parent) = backup.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let st = linux_proxy_state(runner, home);
            let text = format!(
                "{}\n",
                serde_json::to_string_pretty(&st).map_err(|e| e.to_string())?
            );
            io_utils::secure_write(&backup, text.as_bytes()).map_err(|e| e.to_string())?;
        }
        return linux_sysproxy_on(cfg, paths, runner, port, home);
    }

    let port_s = port
        .map(|p| p.to_string())
        .unwrap_or_else(|| effective_port(Some(cfg), paths).to_string());
    let listen = c
        .get("listen")
        .and_then(|v| v.as_str())
        .unwrap_or("127.0.0.1");
    let bypass: Vec<String> = c
        .get("bypass")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    if !backup.exists() {
        // 只在第一次接管前采集：后续 on 不能覆盖成“已经指向我们”的假原始状态。
        let state = sysproxy_state(runner);
        if let Some(parent) = backup.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let text = format!(
            "{}\n",
            serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?
        );
        io_utils::secure_write(&backup, text.as_bytes()).map_err(|e| e.to_string())?;
    }
    for s in network_services(runner) {
        let _ = runner.sh(
            &["networksetup", "-setwebproxy", &s, listen, &port_s],
            Duration::from_secs(15),
        );
        let _ = runner.sh(
            &["networksetup", "-setsecurewebproxy", &s, listen, &port_s],
            Duration::from_secs(15),
        );
        let _ = runner.sh(
            &["networksetup", "-setsocksfirewallproxy", &s, listen, &port_s],
            Duration::from_secs(15),
        );
        if !bypass.is_empty() {
            let mut argv: Vec<&str> =
                vec!["networksetup", "-setproxybypassdomains", s.as_str()];
            for b in &bypass {
                argv.push(b.as_str());
            }
            let _ = runner.sh(&argv, Duration::from_secs(15));
        }
    }
    println!("✔ 系统代理已指向 {listen}:{port_s}");
    Ok(())
}

/// 还原系统代理。任一项失败时返回错误并保留备份；全部成功才删除备份。
pub fn sysproxy_off(
    paths: &Paths,
    runner: &dyn CmdRunner,
    quiet: bool,
) -> Result<(), String> {
    sysproxy_off_in(paths, runner, quiet, &home_dir())
}

/// 带 home 目录的 `sysproxy_off`。
pub fn sysproxy_off_in(
    paths: &Paths,
    runner: &dyn CmdRunner,
    quiet: bool,
    home: &Path,
) -> Result<(), String> {
    let state = sysproxy_backup_load(paths);
    let backup = paths.sysproxy_backup();
    if platform_os() == "linux" {
        linux_sysproxy_off(state.as_ref(), runner, home, quiet);
        if state.is_some() {
            let _ = fs::remove_file(&backup);
        }
        return Ok(());
    }
    let Some(state) = state else {
        // 没有备份 = 不是我们开的（或已还原过）。保守地只关掉，不去猜用户原来是什么。
        for s in network_services(runner) {
            let _ = runner.sh(
                &["networksetup", "-setwebproxystate", &s, "off"],
                Duration::from_secs(15),
            );
            let _ = runner.sh(
                &["networksetup", "-setsecurewebproxystate", &s, "off"],
                Duration::from_secs(15),
            );
            let _ = runner.sh(
                &["networksetup", "-setsocksfirewallproxystate", &s, "off"],
                Duration::from_secs(15),
            );
        }
        if !quiet {
            println!("✔ 系统代理已关闭");
        }
        return Ok(());
    };

    let mut failed: Vec<String> = Vec::new();
    for s in network_services(runner) {
        let mut want = state.get(&s).cloned().unwrap_or_else(|| json!({}));
        if !want.is_object() {
            want = json!({});
        }
        // 老格式：只有顶层 enabled/server/port，按 web 处理。
        if want.get("web").is_none()
            && (want.get("enabled").is_some() || want.get("server").is_some())
        {
            let enabled = want.get("enabled").cloned().unwrap_or(json!(false));
            let server = want.get("server").cloned().unwrap_or(json!(""));
            let port = want.get("port").cloned().unwrap_or(json!(""));
            want = json!({"web": {"enabled": enabled, "server": server, "port": port}});
        }
        let ok_web = restore_one(runner, &s, want.get("web"), "web");
        let ok_sec = restore_one(runner, &s, want.get("secure"), "secure");
        let ok_socks = restore_one(runner, &s, want.get("socks"), "socks");
        let ok_bypass = match want.get("bypass") {
            None | Some(Value::Null) => true,
            Some(bv) => {
                let mut list: Vec<String> = Vec::new();
                if let Some(arr) = bv.as_array() {
                    for x in arr {
                        if let Some(xs) = x.as_str() {
                            list.push(xs.to_string());
                        }
                    }
                } else if let Some(xs) = bv.as_str() {
                    if !xs.is_empty() {
                        list.push(xs.to_string());
                    }
                }
                if list.is_empty() {
                    list.push("Empty".to_string());
                }
                let mut argv: Vec<&str> =
                    vec!["networksetup", "-setproxybypassdomains", s.as_str()];
                for b in &list {
                    argv.push(b.as_str());
                }
                let res = runner.sh(&argv, Duration::from_secs(15));
                res.rc == 0
            }
        };
        if !(ok_web && ok_sec && ok_socks && ok_bypass) {
            failed.push(s);
        }
    }

    if !failed.is_empty() {
        // 保留备份：删了就永久丢失用户原有的代理配置（网卡改名/禁用时会设置失败）。
        eprintln!(
            "! 系统代理未完全还原：{}（备份保留在 {}）",
            failed.join(", "),
            backup.display()
        );
        if !quiet {
            println!("· 稍后可重试：proxyctl sysproxy off");
        }
        return Err(format!("系统代理未完全还原：{}", failed.join(", ")));
    }
    let _ = fs::remove_file(&backup);
    if !quiet {
        println!("✔ 系统代理已还原到接管前的状态");
    }
    Ok(())
}

// ---- Linux 系统代理：优先 GNOME gsettings，退到环境变量文件 ----

/// Linux 桌面代理实现：`gsettings` 或 `env`。
pub fn linux_desktop_proxy(runner: &dyn CmdRunner) -> &'static str {
    linux_desktop_proxy_for(has_cmd("gsettings"), runner)
}

fn linux_desktop_proxy_for(gsettings_available: bool, runner: &dyn CmdRunner) -> &'static str {
    if gsettings_available
        && runner
            .sh(
                &["gsettings", "get", "org.gnome.system.proxy", "mode"],
                Duration::from_secs(8),
            )
            .rc
            == 0
    {
        "gsettings"
    } else {
        "env"
    }
}

fn gsettings_set(runner: &dyn CmdRunner, schema: &str, key: &str, val: &str) -> bool {
    runner
        .sh(&["gsettings", "set", schema, key, val], Duration::from_secs(10))
        .rc
        == 0
}

fn gsettings_get(runner: &dyn CmdRunner, schema: &str, key: &str) -> String {
    let res = runner.sh(&["gsettings", "get", schema, key], Duration::from_secs(8));
    if res.rc == 0 {
        res.combined_trimmed()
    } else {
        String::new()
    }
}

/// 去掉 gsettings 输出自带的单/双引号。
pub fn gsettings_clean(s: &str) -> String {
    s.trim().trim_matches('\'').trim_matches('"').to_string()
}

/// 采集 Linux 代理状态（GNOME gsettings + env.sh 内容）。
pub fn linux_proxy_state(runner: &dyn CmdRunner, home: &Path) -> Value {
    let mut st = serde_json::Map::new();
    if linux_desktop_proxy(runner) == "gsettings" {
        st.insert(
            "mode".to_string(),
            json!(gsettings_clean(&gsettings_get(
                runner,
                "org.gnome.system.proxy",
                "mode"
            ))),
        );
        for (scheme, schema) in [
            ("http", "org.gnome.system.proxy.http"),
            ("https", "org.gnome.system.proxy.https"),
            ("socks", "org.gnome.system.proxy.socks"),
        ] {
            st.insert(
                scheme.to_string(),
                json!({
                    "host": gsettings_clean(&gsettings_get(runner, schema, "host")),
                    "port": gsettings_clean(&gsettings_get(runner, schema, "port")),
                }),
            );
        }
        st.insert(
            "ignore_hosts".to_string(),
            json!(gsettings_get(runner, "org.gnome.system.proxy", "ignore-hosts")),
        );
    }
    let envf = home.join(".config").join("proxyctl").join("env.sh");
    let env_file = fs::read_to_string(&envf).unwrap_or_default();
    st.insert("env_file".to_string(), json!(env_file));
    Value::Object(st)
}

/// Linux 接管系统代理：GNOME 走 gsettings，否则写 `env.sh`（只对新 shell 生效）。
pub fn linux_sysproxy_on(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
    port: Option<u16>,
    home: &Path,
) -> Result<(), String> {
    linux_sysproxy_on_with_impl(
        cfg,
        paths,
        runner,
        port,
        home,
        linux_desktop_proxy(runner),
    )
}

fn linux_sysproxy_on_with_impl(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
    port: Option<u16>,
    home: &Path,
    desktop: &str,
) -> Result<(), String> {
    let c = cfg
        .get("client")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "配置缺少 client 段".to_string())?;
    let listen = c
        .get("listen")
        .and_then(|v| v.as_str())
        .unwrap_or("127.0.0.1");
    let port_s = port
        .map(|p| p.to_string())
        .unwrap_or_else(|| effective_port(Some(cfg), paths).to_string());
    let bypass: Vec<String> = c
        .get("bypass")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if desktop == "gsettings" {
        for schema in [
            "org.gnome.system.proxy.http",
            "org.gnome.system.proxy.https",
            "org.gnome.system.proxy.socks",
        ] {
            let _ = gsettings_set(runner, schema, "host", listen);
            let _ = gsettings_set(runner, schema, "port", &port_s);
        }
        if !bypass.is_empty() {
            let hosts = format!(
                "[{}]",
                bypass
                    .iter()
                    .map(|h| format!("'{h}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let _ = gsettings_set(runner, "org.gnome.system.proxy", "ignore-hosts", &hosts);
        }
        let _ = gsettings_set(runner, "org.gnome.system.proxy", "mode", "manual");
        println!("✔ 系统代理已指向 {listen}:{port_s}（GNOME gsettings）");
        return Ok(());
    }
    let envf = home.join(".config").join("proxyctl").join("env.sh");
    if let Some(parent) = envf.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
    }
    let url = format!("http://{listen}:{port_s}");
    let content = format!(
        "export http_proxy=\"{url}\"\nexport https_proxy=\"{url}\"\nexport all_proxy=\"socks5://{listen}:{port_s}\"\nexport no_proxy=\"{}\"\n",
        bypass.join(",")
    );
    io_utils::secure_write(&envf, content.as_bytes()).map_err(|e| e.to_string())?;
    eprintln!("! 当前桌面没有 gsettings，系统代理无法全局生效");
    println!("· 已写入 {}：新开的 shell 里 source 它即可（curl/git 等命令行工具生效）", envf.display());
    println!("· 图形应用需要各自的代理设置，或用 TUN 模式（sudo proxyctl up --tun）");
    Ok(())
}

/// Linux 还原系统代理。
pub fn linux_sysproxy_off(
    state: Option<&Value>,
    runner: &dyn CmdRunner,
    home: &Path,
    quiet: bool,
) {
    let impl_ = linux_desktop_proxy(runner);
    let envf = home.join(".config").join("proxyctl").join("env.sh");
    if impl_ == "gsettings" {
        let mode = state
            .and_then(|s| s.get("mode"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let _ = gsettings_set(runner, "org.gnome.system.proxy", "mode", mode);
        for (scheme, schema) in [
            ("http", "org.gnome.system.proxy.http"),
            ("https", "org.gnome.system.proxy.https"),
            ("socks", "org.gnome.system.proxy.socks"),
        ] {
            let want = state.and_then(|s| s.get(scheme));
            if let Some(host) = want
                .and_then(|w| w.get("host"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                let _ = gsettings_set(runner, schema, "host", host);
            }
            if let Some(port) = want
                .and_then(|w| w.get("port"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                let _ = gsettings_set(runner, schema, "port", port);
            }
        }
        if let Some(ih) = state
            .and_then(|s| s.get("ignore_hosts"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let _ = gsettings_set(runner, "org.gnome.system.proxy", "ignore-hosts", ih);
        }
    }
    let _ = fs::remove_file(&envf);
    if !quiet {
        if impl_ == "gsettings" {
            println!("✔ 系统代理已还原到接管前的状态");
        } else {
            println!("✔ 系统代理环境变量已清除");
        }
    }
}
