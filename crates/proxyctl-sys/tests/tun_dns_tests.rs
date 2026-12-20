#![cfg(target_os = "macos")]

//! `proxyctl-sys` TUN DNS / 系统代理集成测试。
//!
//! 全部外部命令通过自定义 `CmdRunner` mock 执行，绝不调用真实 `networksetup`，
//! 文件系统操作隔离在 `tempfile::TempDir` 中。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use proxyctl_core::Paths;
use proxyctl_sys::platform::{CmdResult, CmdRunner};
use proxyctl_sys::sysproxy::{
    sysproxy_off_in, sysproxy_on_in, sysproxy_state, ProxySetting, ServiceProxyState,
};
use proxyctl_sys::tun_dns::{dns_misconfigured, dns_override_off, dns_override_on};
use serde_json::{json, Value};
use tempfile::TempDir;

fn ok_result() -> CmdResult {
    CmdResult {
        rc: 0,
        stdout: String::new(),
        stderr: String::new(),
    }
}

fn fail_result(msg: impl Into<String>) -> CmdResult {
    CmdResult {
        rc: 1,
        stdout: String::new(),
        stderr: msg.into(),
    }
}

fn proxy(enabled: bool, server: &str, port: &str) -> ProxySetting {
    ProxySetting {
        enabled,
        server: server.to_string(),
        port: port.to_string(),
    }
}

fn service_state(web: ProxySetting, bypass: &[&str]) -> ServiceProxyState {
    ServiceProxyState {
        enabled: web.enabled,
        server: web.server.clone(),
        port: web.port.clone(),
        web,
        secure: ProxySetting::default(),
        socks: ProxySetting::default(),
        bypass: bypass.iter().map(|s| (*s).to_string()).collect(),
    }
}

/// 纯内存的 `networksetup` mock：模拟服务列表、DNS 与三类代理状态。
struct MockRunner {
    services: Vec<String>,
    dns: Mutex<BTreeMap<String, Vec<String>>>,
    proxies: Mutex<BTreeMap<String, ServiceProxyState>>,
    fail_set_dns: Mutex<HashSet<String>>,
    fail_restore_dns: Mutex<HashSet<String>>,
    fail_proxy_restore: Mutex<HashSet<String>>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl MockRunner {
    fn new(services: &[&str]) -> Self {
        Self {
            services: services.iter().map(|s| (*s).to_string()).collect(),
            dns: Mutex::new(BTreeMap::new()),
            proxies: Mutex::new(BTreeMap::new()),
            fail_set_dns: Mutex::new(HashSet::new()),
            fail_restore_dns: Mutex::new(HashSet::new()),
            fail_proxy_restore: Mutex::new(HashSet::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn set_dns(&self, service: &str, vals: &[&str]) {
        self.dns
            .lock()
            .unwrap()
            .insert(service.to_string(), vals.iter().map(|v| (*v).to_string()).collect());
    }

    fn dns_of(&self, service: &str) -> Vec<String> {
        self.dns
            .lock()
            .unwrap()
            .get(service)
            .cloned()
            .unwrap_or_default()
    }

    fn set_proxy(&self, service: &str, state: ServiceProxyState) {
        self.proxies
            .lock()
            .unwrap()
            .insert(service.to_string(), state);
    }

    fn proxy_of(&self, service: &str) -> ServiceProxyState {
        self.proxies
            .lock()
            .unwrap()
            .get(service)
            .cloned()
            .unwrap_or_default()
    }

    fn mark_fail_set_dns(&self, service: &str) {
        self.fail_set_dns.lock().unwrap().insert(service.to_string());
    }

    fn clear_fail_set_dns(&self) {
        self.fail_set_dns.lock().unwrap().clear();
    }

    fn mark_fail_restore_dns(&self, service: &str) {
        self.fail_restore_dns.lock().unwrap().insert(service.to_string());
    }

    fn clear_fail_restore_dns(&self) {
        self.fail_restore_dns.lock().unwrap().clear();
    }

    fn mark_fail_proxy_restore(&self, service: &str) {
        self.fail_proxy_restore
            .lock()
            .unwrap()
            .insert(service.to_string());
    }

    fn clear_fail_proxy_restore(&self) {
        self.fail_proxy_restore.lock().unwrap().clear();
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    fn has_call(&self, expected: &[&str]) -> bool {
        self.calls()
            .iter()
            .any(|c| c.iter().map(String::as_str).eq(expected.iter().copied()))
    }
}

impl CmdRunner for MockRunner {
    fn run_cmd(&self, argv: &[String], _timeout: Duration) -> CmdResult {
        self.calls.lock().unwrap().push(argv.to_vec());
        let a: Vec<&str> = argv.iter().map(String::as_str).collect();
        if a.is_empty() {
            return fail_result("empty argv");
        }
        if a[0] != "networksetup" {
            return CmdResult {
                rc: 127,
                stdout: String::new(),
                stderr: format!("unexpected command: {}", a[0]),
            };
        }
        let cmd = a.get(1).copied().unwrap_or("");
        match cmd {
            "-listallnetworkservices" => {
                let mut out = String::from(
                    "An asterisk (*) denotes that a network service is disabled.\n",
                );
                for s in &self.services {
                    out.push_str(s);
                    out.push('\n');
                }
                CmdResult {
                    rc: 0,
                    stdout: out,
                    stderr: String::new(),
                }
            }
            "-getdnsservers" => {
                let s = a[2];
                let vals = self.dns_of(s);
                let out = if vals.is_empty() {
                    format!("There aren't any DNS Servers set on {s}.\n")
                } else {
                    vals.iter().map(|v| format!("{v}\n")).collect::<String>()
                };
                CmdResult {
                    rc: 0,
                    stdout: out,
                    stderr: String::new(),
                }
            }
            "-setdnsservers" => {
                let s = a[2];
                let failed = self.fail_set_dns.lock().unwrap().contains(s)
                    || self.fail_restore_dns.lock().unwrap().contains(s);
                if failed {
                    return fail_result(format!(
                        "** Error: Unable to set DNS servers on {s}.\n"
                    ));
                }
                let mut vals: Vec<String> =
                    a[3..].iter().map(|v| (*v).to_string()).collect();
                if vals.len() == 1 && vals[0] == "Empty" {
                    vals.clear();
                }
                self.dns.lock().unwrap().insert(s.to_string(), vals);
                ok_result()
            }
            "-getwebproxy" | "-getsecurewebproxy" | "-getsocksfirewallproxy" => {
                let s = a[2];
                let st = self.proxy_of(s);
                let px = match cmd {
                    "-getwebproxy" => st.web,
                    "-getsecurewebproxy" => st.secure,
                    _ => st.socks,
                };
                let port = if px.port.is_empty() {
                    "0".to_string()
                } else {
                    px.port
                };
                let out = format!(
                    "Enabled: {}\nServer: {}\nPort: {}\nAuthenticated Proxy Enabled: 0\n",
                    if px.enabled { "Yes" } else { "No" },
                    px.server,
                    port,
                );
                CmdResult {
                    rc: 0,
                    stdout: out,
                    stderr: String::new(),
                }
            }
            "-getproxybypassdomains" => {
                let s = a[2];
                let st = self.proxy_of(s);
                let out = if st.bypass.is_empty() {
                    format!("There aren't any bypass domains set on {s}.\n")
                } else {
                    st.bypass
                        .iter()
                        .map(|d| format!("{d}\n"))
                        .collect::<String>()
                };
                CmdResult {
                    rc: 0,
                    stdout: out,
                    stderr: String::new(),
                }
            }
            "-setwebproxy" | "-setsecurewebproxy" | "-setsocksfirewallproxy" => {
                let s = a[2];
                if self.fail_proxy_restore.lock().unwrap().contains(s) {
                    return fail_result(format!("** Error: Unable to set proxy on {s}.\n"));
                }
                let server = a[3].to_string();
                let port = a[4].to_string();
                let mut map = self.proxies.lock().unwrap();
                let st = map.entry(s.to_string()).or_default();
                {
                    let target = match cmd {
                        "-setwebproxy" => &mut st.web,
                        "-setsecurewebproxy" => &mut st.secure,
                        _ => &mut st.socks,
                    };
                    target.enabled = true;
                    target.server = server;
                    target.port = port;
                }
                if cmd == "-setwebproxy" {
                    st.enabled = st.web.enabled;
                    st.server = st.web.server.clone();
                    st.port = st.web.port.clone();
                }
                ok_result()
            }
            "-setwebproxystate"
            | "-setsecurewebproxystate"
            | "-setsocksfirewallproxystate" => {
                let s = a[2];
                if self.fail_proxy_restore.lock().unwrap().contains(s) {
                    return fail_result(format!(
                        "** Error: Unable to set proxy state on {s}.\n"
                    ));
                }
                let enabled = a.get(3).copied() == Some("on");
                let mut map = self.proxies.lock().unwrap();
                let st = map.entry(s.to_string()).or_default();
                match cmd {
                    "-setwebproxystate" => {
                        st.web.enabled = enabled;
                        st.enabled = enabled;
                    }
                    "-setsecurewebproxystate" => st.secure.enabled = enabled,
                    _ => st.socks.enabled = enabled,
                }
                ok_result()
            }
            "-setproxybypassdomains" => {
                let s = a[2];
                if self.fail_proxy_restore.lock().unwrap().contains(s) {
                    return fail_result(format!(
                        "** Error: Unable to set bypass domains on {s}.\n"
                    ));
                }
                let mut domains: Vec<String> =
                    a[3..].iter().map(|v| (*v).to_string()).collect();
                if domains.len() == 1 && domains[0] == "Empty" {
                    domains.clear();
                }
                let mut map = self.proxies.lock().unwrap();
                map.entry(s.to_string()).or_default().bypass = domains;
                ok_result()
            }
            other => CmdResult {
                rc: 127,
                stdout: String::new(),
                stderr: format!("unexpected networksetup arg: {other}"),
            },
        }
    }
}

fn temp_paths() -> (TempDir, Paths) {
    let td = tempfile::tempdir().unwrap();
    let paths = Paths::new(td.path());
    (td, paths)
}

fn tun_cfg() -> Value {
    json!({"client": {"tun": {"enabled": true, "dns_addr": "172.19.0.2"}}})
}

fn mode_of(p: &Path) -> u32 {
    fs::metadata(p)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(p).expect("read backup")).expect("parse backup json")
}

#[test]
fn f1_existing_0600_backup_forced_0644_and_off_restores_and_deletes() {
    let (_td, paths) = temp_paths();
    let backup = paths.dns_backup();
    fs::create_dir_all(backup.parent().unwrap()).unwrap();
    fs::write(&backup, r#"{"Wi-Fi": ["8.8.8.8"]}"#).unwrap();
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(mode_of(&backup), 0o600);

    let mock = MockRunner::new(&["Wi-Fi", "Belkin USB-C LAN"]);
    mock.set_dns("Wi-Fi", &["8.8.8.8"]);

    dns_override_on(&tun_cfg(), &paths, &mock).expect("dns on");
    assert_eq!(
        mode_of(&backup),
        0o644,
        "已存在的 0600 备份也必须强制 chmod 0644"
    );
    assert_eq!(
        read_json(&backup),
        json!({"Wi-Fi": ["8.8.8.8"]}),
        "已有备份不得被覆盖"
    );
    assert!(mock.has_call(&["networksetup", "-setdnsservers", "Wi-Fi", "172.19.0.2"]));
    assert!(mock.has_call(&[
        "networksetup",
        "-setdnsservers",
        "Belkin USB-C LAN",
        "172.19.0.2"
    ]));

    // 再次模拟 root 留下的 0600：dns off 仍应能读备份并还原
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o600)).unwrap();
    dns_override_off(&paths, &mock, true).expect("dns off");
    assert!(!backup.exists(), "还原成功后删除备份");
    assert_eq!(mock.dns_of("Wi-Fi"), vec!["8.8.8.8".to_string()]);
    assert!(mock.dns_of("Belkin USB-C LAN").is_empty());
    assert!(mock.has_call(&[
        "networksetup",
        "-setdnsservers",
        "Belkin USB-C LAN",
        "Empty"
    ]));
}

#[test]
fn f1_fresh_dns_backup_is_written_0644() {
    let (_td, paths) = temp_paths();
    let mock = MockRunner::new(&["Wi-Fi"]);
    mock.set_dns("Wi-Fi", &["1.1.1.1"]);

    dns_override_on(&tun_cfg(), &paths, &mock).expect("dns on");
    let backup = paths.dns_backup();
    assert_eq!(mode_of(&backup), 0o644, "新写出的 DNS 备份必须是 0644");
    assert_eq!(read_json(&backup), json!({"Wi-Fi": ["1.1.1.1"]}));

    dns_override_off(&paths, &mock, true).expect("dns off");
    assert!(!backup.exists());
    assert_eq!(mock.dns_of("Wi-Fi"), vec!["1.1.1.1".to_string()]);
}

#[test]
fn f6_tun_dns_not_recorded_as_original_and_restores_empty() {
    let (_td, paths) = temp_paths();
    let mock = MockRunner::new(&["Wi-Fi", "Belkin USB-C LAN"]);
    mock.set_dns("Wi-Fi", &["172.19.0.2"]);
    mock.set_dns("Belkin USB-C LAN", &["1.1.1.1"]);

    dns_override_on(&tun_cfg(), &paths, &mock).expect("dns on");
    let backup = paths.dns_backup();
    let state = read_json(&backup);
    assert_eq!(
        state["Wi-Fi"],
        json!([]),
        "当前 DNS 指向 TUN 时必须记为空列表，不能把 TUN IP 当成原始 DNS"
    );
    assert_eq!(state["Belkin USB-C LAN"], json!(["1.1.1.1"]));

    dns_override_off(&paths, &mock, true).expect("dns off");
    assert!(!backup.exists());
    assert!(mock.dns_of("Wi-Fi").is_empty());
    assert!(mock.has_call(&["networksetup", "-setdnsservers", "Wi-Fi", "Empty"]));
    assert_eq!(
        mock.dns_of("Belkin USB-C LAN"),
        vec!["1.1.1.1".to_string()]
    );
}

#[test]
fn f4_dns_off_keeps_backup_on_failure_then_deletes_after_success() {
    let (_td, paths) = temp_paths();
    let mock = MockRunner::new(&["Wi-Fi", "Belkin USB-C LAN"]);
    mock.set_dns("Wi-Fi", &["8.8.8.8"]);
    let cfg = tun_cfg();

    dns_override_on(&cfg, &paths, &mock).expect("dns on");
    let backup = paths.dns_backup();
    assert!(backup.exists());

    mock.mark_fail_restore_dns("Wi-Fi");
    let err = dns_override_off(&paths, &mock, true).expect_err("部分网卡还原失败必须报错");
    assert!(err.contains("Wi-Fi"), "错误信息应指明失败网卡: {err}");
    assert!(backup.exists(), "有网卡还原失败时必须保留备份");

    mock.clear_fail_restore_dns();
    dns_override_off(&paths, &mock, true).expect("重试成功");
    assert!(!backup.exists(), "全部网卡成功后才删除备份");
    assert_eq!(mock.dns_of("Wi-Fi"), vec!["8.8.8.8".to_string()]);
    assert!(mock.dns_of("Belkin USB-C LAN").is_empty());
}

#[test]
fn dns_off_without_backup_is_noop() {
    let (_td, paths) = temp_paths();
    let mock = MockRunner::new(&["Wi-Fi"]);
    dns_override_off(&paths, &mock, true).expect("无备份也应成功");
    assert!(!paths.dns_backup().exists());
    assert!(mock.calls().is_empty(), "没有备份时不应调用 networksetup");
}

#[test]
fn f10_dns_on_checks_networksetup_rc_and_keeps_backup() {
    let (_td, paths) = temp_paths();
    let mock = MockRunner::new(&["Wi-Fi", "Belkin USB-C LAN"]);
    mock.set_dns("Wi-Fi", &["8.8.8.8"]);
    mock.set_dns("Belkin USB-C LAN", &["1.1.1.1"]);
    mock.mark_fail_set_dns("Wi-Fi");

    let cfg = tun_cfg();
    let err = dns_override_on(&cfg, &paths, &mock).expect_err("networksetup 失败必须报错");
    assert!(err.contains("Wi-Fi"), "错误信息应指明失败网卡: {err}");
    let backup = paths.dns_backup();
    assert!(backup.exists(), "设置失败时必须保留备份");
    assert_eq!(mode_of(&backup), 0o644);
    assert_eq!(
        read_json(&backup),
        json!({"Wi-Fi": ["8.8.8.8"], "Belkin USB-C LAN": ["1.1.1.1"]}),
        "备份记录的是接管前的原始 DNS"
    );
    assert_eq!(
        mock.dns_of("Belkin USB-C LAN"),
        vec!["172.19.0.2".to_string()]
    );

    // 修复后重试：不覆盖旧备份，还原仍回到真正的原始 DNS
    mock.clear_fail_set_dns();
    dns_override_on(&cfg, &paths, &mock).expect("重试 dns on");
    assert_eq!(read_json(&backup)["Wi-Fi"], json!(["8.8.8.8"]));
    dns_override_off(&paths, &mock, true).expect("dns off");
    assert!(!backup.exists());
    assert_eq!(mock.dns_of("Wi-Fi"), vec!["8.8.8.8".to_string()]);
    assert_eq!(
        mock.dns_of("Belkin USB-C LAN"),
        vec!["1.1.1.1".to_string()]
    );
}

#[test]
fn dns_misconfigured_detects_services_not_pointing_to_tun() {
    let mock = MockRunner::new(&["Wi-Fi", "Belkin USB-C LAN", "Thunderbolt Ethernet"]);
    mock.set_dns("Wi-Fi", &["172.19.0.2"]);
    mock.set_dns("Belkin USB-C LAN", &["8.8.8.8"]);
    // Thunderbolt Ethernet 没有 DNS，也应视为未指向 TUN

    let cfg = tun_cfg();
    assert_eq!(
        dns_misconfigured(&cfg, &mock),
        vec![
            "Belkin USB-C LAN".to_string(),
            "Thunderbolt Ethernet".to_string()
        ]
    );

    let (_td, paths) = temp_paths();
    dns_override_on(&cfg, &paths, &mock).expect("dns on");
    assert!(
        dns_misconfigured(&cfg, &mock).is_empty(),
        "全部服务指向 TUN 后不应误报"
    );
    dns_override_off(&paths, &mock, true).expect("dns off");
}

#[test]
fn sysproxy_state_collects_proxy_fields_per_service() {
    let mock = MockRunner::new(&["Wi-Fi", "Belkin USB-C LAN"]);
    mock.set_proxy(
        "Wi-Fi",
        service_state(
            proxy(true, "192.168.1.9", "8080"),
            &["*.corp.example", "localhost"],
        ),
    );
    mock.set_proxy(
        "Belkin USB-C LAN",
        service_state(ProxySetting::default(), &[]),
    );

    let st = sysproxy_state(&mock);
    assert_eq!(st.len(), 2);
    let wifi = &st["Wi-Fi"];
    assert!(wifi.enabled);
    assert_eq!(wifi.server, "192.168.1.9");
    assert_eq!(wifi.port, "8080");
    assert_eq!(
        wifi.web,
        ProxySetting {
            enabled: true,
            server: "192.168.1.9".to_string(),
            port: "8080".to_string(),
        }
    );
    assert!(!wifi.secure.enabled);
    assert!(!wifi.socks.enabled);
    assert_eq!(
        wifi.bypass,
        vec!["*.corp.example".to_string(), "localhost".to_string()]
    );

    let lan = &st["Belkin USB-C LAN"];
    assert!(!lan.enabled);
    assert!(!lan.web.enabled);
    assert!(lan.web.server.is_empty());
    assert!(lan.bypass.is_empty());
}

#[test]
fn sysproxy_on_backs_up_once_and_off_restores_original_state() {
    let (td, paths) = temp_paths();
    let home = td.path().join("home");
    let mock = MockRunner::new(&["Wi-Fi", "Belkin USB-C LAN"]);
    mock.set_proxy(
        "Wi-Fi",
        service_state(proxy(true, "192.168.1.9", "8080"), &["*.corp.example"]),
    );
    let cfg = json!({
        "client": {
            "listen": "127.0.0.1",
            "bypass": ["*.corp.example", "localhost"]
        }
    });

    sysproxy_on_in(&cfg, &paths, &mock, Some(10808), &home).expect("sysproxy on");
    let wifi = mock.proxy_of("Wi-Fi");
    assert_eq!(
        wifi.web,
        ProxySetting {
            enabled: true,
            server: "127.0.0.1".to_string(),
            port: "10808".to_string(),
        }
    );
    assert_eq!(wifi.secure.server, "127.0.0.1");
    assert_eq!(wifi.secure.port, "10808");
    assert_eq!(wifi.socks.server, "127.0.0.1");
    assert_eq!(wifi.socks.port, "10808");
    assert_eq!(
        wifi.bypass,
        vec!["*.corp.example".to_string(), "localhost".to_string()]
    );
    assert_eq!(mock.proxy_of("Belkin USB-C LAN").web.server, "127.0.0.1");

    let backup = paths.sysproxy_backup();
    assert!(backup.exists());
    let saved = read_json(&backup);
    assert_eq!(saved["Wi-Fi"]["web"]["enabled"], json!(true));
    assert_eq!(saved["Wi-Fi"]["web"]["server"], json!("192.168.1.9"));
    assert_eq!(saved["Wi-Fi"]["web"]["port"], json!("8080"));
    assert_eq!(saved["Wi-Fi"]["bypass"], json!(["*.corp.example"]));
    assert_eq!(saved["Belkin USB-C LAN"]["web"]["enabled"], json!(false));

    // 二次 on 不得把“已经指向本机”的状态覆盖进备份
    sysproxy_on_in(&cfg, &paths, &mock, Some(10808), &home).expect("sysproxy on twice");
    let saved_again = read_json(&backup);
    assert_eq!(saved_again["Wi-Fi"]["web"]["server"], json!("192.168.1.9"));

    sysproxy_off_in(&paths, &mock, true, &home).expect("sysproxy off");
    assert!(!backup.exists(), "全部还原成功后才删除备份");
    let restored = mock.proxy_of("Wi-Fi");
    assert_eq!(
        restored.web,
        ProxySetting {
            enabled: true,
            server: "192.168.1.9".to_string(),
            port: "8080".to_string(),
        }
    );
    assert!(!restored.secure.enabled);
    assert!(!restored.socks.enabled);
    assert_eq!(restored.bypass, vec!["*.corp.example".to_string()]);
    assert!(!mock.proxy_of("Belkin USB-C LAN").web.enabled);
    assert!(mock.has_call(&[
        "networksetup",
        "-setwebproxy",
        "Wi-Fi",
        "192.168.1.9",
        "8080"
    ]));
    assert!(mock.has_call(&[
        "networksetup",
        "-setsecurewebproxystate",
        "Wi-Fi",
        "off"
    ]));
    assert!(mock.has_call(&[
        "networksetup",
        "-setproxybypassdomains",
        "Wi-Fi",
        "*.corp.example"
    ]));
    assert!(mock.has_call(&[
        "networksetup",
        "-setproxybypassdomains",
        "Belkin USB-C LAN",
        "Empty"
    ]));
}

#[test]
fn sysproxy_off_keeps_backup_on_failure_and_retries() {
    let (td, paths) = temp_paths();
    let home = td.path().join("home");
    let mock = MockRunner::new(&["Wi-Fi", "Belkin USB-C LAN"]);
    mock.set_proxy(
        "Wi-Fi",
        service_state(proxy(true, "192.168.1.9", "8080"), &["*.corp.example"]),
    );
    let cfg = json!({"client": {"listen": "127.0.0.1"}});

    sysproxy_on_in(&cfg, &paths, &mock, Some(10808), &home).expect("sysproxy on");
    let backup = paths.sysproxy_backup();
    assert!(backup.exists());

    mock.mark_fail_proxy_restore("Wi-Fi");
    let err = sysproxy_off_in(&paths, &mock, true, &home).expect_err("还原失败必须报错");
    assert!(err.contains("Wi-Fi"), "错误信息应指明失败网卡: {err}");
    assert!(backup.exists(), "有网卡还原失败时必须保留备份");

    mock.clear_fail_proxy_restore();
    sysproxy_off_in(&paths, &mock, true, &home).expect("重试成功");
    assert!(!backup.exists(), "全部还原成功后才删除备份");
    let restored = mock.proxy_of("Wi-Fi");
    assert_eq!(restored.web.server, "192.168.1.9");
    assert_eq!(restored.web.port, "8080");
    assert_eq!(restored.bypass, vec!["*.corp.example".to_string()]);
}

#[test]
fn sysproxy_off_without_backup_only_disables_proxies() {
    let (td, paths) = temp_paths();
    let home = td.path().join("home");
    let mock = MockRunner::new(&["Wi-Fi"]);
    mock.set_proxy(
        "Wi-Fi",
        service_state(proxy(true, "10.0.0.1", "3128"), &["localhost"]),
    );

    sysproxy_off_in(&paths, &mock, true, &home).expect("无备份 off");
    assert!(!paths.sysproxy_backup().exists());
    let st = mock.proxy_of("Wi-Fi");
    assert!(!st.web.enabled, "无备份时只关闭 web 代理");
    assert_eq!(st.web.server, "10.0.0.1", "不得猜测/写回服务器地址");
    assert!(!st.secure.enabled);
    assert!(!st.socks.enabled);
    assert_eq!(st.bypass, vec!["localhost".to_string()], "无备份时不动 bypass");
    assert!(mock.has_call(&["networksetup", "-setwebproxystate", "Wi-Fi", "off"]));
    assert!(mock.has_call(&[
        "networksetup",
        "-setsecurewebproxystate",
        "Wi-Fi",
        "off"
    ]));
    assert!(mock.has_call(&[
        "networksetup",
        "-setsocksfirewallproxystate",
        "Wi-Fi",
        "off"
    ]));
    assert!(!mock
        .calls()
        .iter()
        .any(|c| c.get(1).map(String::as_str) == Some("-setwebproxy")));
    assert!(!mock
        .calls()
        .iter()
        .any(|c| c.get(1).map(String::as_str) == Some("-setproxybypassdomains")));
}
