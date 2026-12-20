#![allow(dead_code)]

use proxyctl_core::apply::{
    record_applied_real, ApplyEnv, PostStartOptions, PostStartResult, RestartOptions,
    RestartResult,
};
use proxyctl_core::config::load_cfg;
use proxyctl_core::paths::Paths;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// 与 tests/fixtures/nodes.sample.json 一致的 Hysteria2 节点类型。
pub const HY2_TYPE: &str = "hysteria2";

pub fn sample_fixture() -> Value {
    json!({
        "core": {"path": "bin/sing-box", "source": ""},
        "client": {
            "mixed_port": 10808,
            "api_port": 10813,
            "listen": "127.0.0.1",
            "system_proxy": true,
            "bypass": [
                "localhost", "127.0.0.1", "::1", "*.local",
                "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16"
            ],
            "bootstrap_dns": "https://doh.pub/dns-query",
            "direct_dns": "https://dns.alidns.com/dns-query",
            "remote_dns": "https://cloudflare-dns.com/dns-query",
            "log_level": "warn",
            "cn_direct": true,
            "ad_block": true,
            "block_quic": true,
            "direct_domains": ["opencode.ai", "z.ai", "zcode-ai.com", "bigmodel.cn", "chatglm.site"],
            "proxy_domains": ["googleapis.cn", "gstatic.com"],
            "tun": {"enabled": false, "dns_addr": "172.19.0.2", "block_ipv6": true}
        },
        "nodes": [
            {
                "name": "sample-hy2",
                "type": HY2_TYPE,
                "server": "203.0.113.10",
                "port": 20000,
                "method": "",
                "password": "test-pass-a",
                "remark": "测试节点 A"
            },
            {
                "name": "sample-ss",
                "type": "shadowsocks",
                "server": "203.0.113.11",
                "port": 8388,
                "method": "aes-128-gcm",
                "password": "test-pass-b",
                "remark": "测试节点 B"
            }
        ],
        "active": "sample-hy2",
        "prefer": ["sample-hy2", "sample-ss"]
    })
}

pub struct TestEnv {
    pub _dir: tempfile::TempDir,
    pub paths: Paths,
    pub cfg: Value,
}

/// 隔离环境：临时目录 + fixture 节点 + 合并默认值后的配置。
pub fn fresh() -> TestEnv {
    let dir = tempfile::tempdir().expect("create tempdir");
    let paths = Paths::new(dir.path());
    let fixture = sample_fixture();
    fs::write(
        paths.nodes_json(),
        serde_json::to_string_pretty(&fixture).expect("serialize fixture"),
    )
    .expect("write fixture nodes.json");
    let cfg = load_cfg(&paths, false).expect("load fixture cfg");
    TestEnv {
        _dir: dir,
        paths,
        cfg,
    }
}

/// 在临时目录里写一个假的 sing-box 可执行脚本（不触碰真实内核）。
pub fn fake_core(paths: &Paths, script_body: &str) -> PathBuf {
    let p = paths.root.join("fake-sing-box");
    fs::write(&p, script_body).expect("write fake core");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod fake core");
    }
    p
}

/// 预造占位 .srs，让 rule_set_defs 在干净环境里也能生成完整骨架。
pub fn seed_srss(paths: &Paths, tags: &[&str]) {
    let dir = paths.assets_srss_dir();
    fs::create_dir_all(&dir).expect("mkdir srss");
    for tag in tags {
        let mut body = b"SRS".to_vec();
        body.extend_from_slice(&[0u8; 128]);
        fs::write(dir.join(format!("{tag}.srs")), body).expect("write placeholder srs");
    }
}

/// 仓库自带的本机只读 sing-box（存在才跑真内核校验用例）。
pub fn repo_core() -> Option<PathBuf> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("bin")
        .join("sing-box");
    if p.exists() {
        Some(p)
    } else {
        None
    }
}

/// 可编排的 ApplyEnv：记录全部外部副作用，不触碰真实内核/网络/系统代理。
pub struct MockEnv {
    pub pid: RefCell<Option<i64>>,
    pub check_rendered: Option<(bool, String)>,
    pub validate_fail: Option<(String, String)>,
    pub validate_calls: RefCell<Vec<String>>,
    pub wait_errors: BTreeMap<String, String>,
    pub wait_calls: RefCell<Vec<Vec<String>>>,
    pub live_active: RefCell<Option<String>>,
    pub switch_error: Option<String>,
    pub switch_calls: RefCell<Vec<String>>,
    pub mismatch: Option<String>,
    pub pid_start: Option<f64>,
    pub root: bool,
    pub core_exists: bool,
    pub start_results: RefCell<Vec<(bool, String)>>,
    pub start_calls: RefCell<Vec<(PathBuf, bool)>>,
    pub stop_error: Option<String>,
    pub stop_calls: RefCell<usize>,
    pub wait_port_results: RefCell<Vec<bool>>,
    pub wait_port_calls: RefCell<usize>,
    pub post_results: RefCell<Vec<PostStartResult>>,
    pub post_error: Option<String>,
    pub post_calls: RefCell<Vec<(Value, PostStartOptions)>>,
    pub sysproxy_off_calls: RefCell<Vec<bool>>,
    pub dns_override_off_calls: RefCell<Vec<bool>>,
    pub utun_ready: bool,
    pub record_calls: RefCell<Vec<(Value, Option<PathBuf>)>>,
    pub prepared_result: Option<RestartResult>,
    pub events: RefCell<Vec<String>>,
}

impl Default for MockEnv {
    fn default() -> Self {
        Self {
            pid: RefCell::new(None),
            check_rendered: None,
            validate_fail: None,
            validate_calls: RefCell::new(Vec::new()),
            wait_errors: BTreeMap::new(),
            wait_calls: RefCell::new(Vec::new()),
            live_active: RefCell::new(None),
            switch_error: None,
            switch_calls: RefCell::new(Vec::new()),
            mismatch: None,
            pid_start: None,
            root: false,
            core_exists: false,
            start_results: RefCell::new(Vec::new()),
            start_calls: RefCell::new(Vec::new()),
            stop_error: None,
            stop_calls: RefCell::new(0),
            wait_port_results: RefCell::new(Vec::new()),
            wait_port_calls: RefCell::new(0),
            post_results: RefCell::new(Vec::new()),
            post_error: None,
            post_calls: RefCell::new(Vec::new()),
            sysproxy_off_calls: RefCell::new(Vec::new()),
            dns_override_off_calls: RefCell::new(Vec::new()),
            utun_ready: false,
            record_calls: RefCell::new(Vec::new()),
            prepared_result: None,
            events: RefCell::new(Vec::new()),
        }
    }
}

pub fn mock_env() -> MockEnv {
    MockEnv {
        core_exists: true,
        ..Default::default()
    }
}

impl ApplyEnv for MockEnv {
    fn running_pid(&self, _paths: &Paths) -> Option<i64> {
        *self.pid.borrow()
    }

    fn check_rendered(&self, _paths: &Paths, _cfg: &Value) -> (bool, String) {
        self.check_rendered
            .clone()
            .unwrap_or_else(|| (true, String::new()))
    }

    fn validate_ruleset_file(
        &self,
        _paths: &Paths,
        _cfg: &Value,
        tag: &str,
        _text: &str,
    ) -> (bool, String) {
        self.validate_calls.borrow_mut().push(tag.to_string());
        if let Some((t, why)) = &self.validate_fail {
            if t == tag {
                return (false, why.clone());
            }
        }
        (true, String::new())
    }

    fn wait_ruleset_reload(
        &self,
        _paths: &Paths,
        tags: &[String],
        _offset: u64,
        _timeout_secs: f64,
    ) -> BTreeMap<String, String> {
        self.wait_calls.borrow_mut().push(tags.to_vec());
        self.wait_errors.clone()
    }

    fn live_active(&self, _paths: &Paths, _cfg: &Value) -> Option<String> {
        self.live_active.borrow().clone()
    }

    fn switch_active(&self, _paths: &Paths, _cfg: &Value, target: &str) -> Result<(), String> {
        self.switch_calls.borrow_mut().push(target.to_string());
        if let Some(e) = &self.switch_error {
            return Err(e.clone());
        }
        *self.live_active.borrow_mut() = Some(target.to_string());
        Ok(())
    }

    fn reload_effect_mismatch(&self, _paths: &Paths, _cfg: &Value) -> Option<String> {
        self.mismatch.clone()
    }

    fn pid_start_epoch(&self, _pid: i64) -> Option<f64> {
        self.pid_start
    }

    fn is_root(&self) -> bool {
        self.root
    }

    fn start_core_try(
        &self,
        _paths: &Paths,
        _cfg: &Value,
        config_path: &Path,
        quiet: bool,
    ) -> (bool, String) {
        self.start_calls
            .borrow_mut()
            .push((config_path.to_path_buf(), quiet));
        self.events.borrow_mut().push("start".to_string());
        let res = {
            let mut q = self.start_results.borrow_mut();
            if q.is_empty() {
                (true, "pid 4242".to_string())
            } else {
                q.remove(0)
            }
        };
        if res.0 {
            *self.pid.borrow_mut() = Some(4242);
        }
        res
    }

    fn stop_core(
        &self,
        _paths: &Paths,
        _quiet: bool,
        _clear_active: bool,
        _strict: bool,
    ) -> Result<(), String> {
        *self.stop_calls.borrow_mut() += 1;
        self.events.borrow_mut().push("stop".to_string());
        if let Some(e) = &self.stop_error {
            return Err(e.clone());
        }
        *self.pid.borrow_mut() = None;
        Ok(())
    }

    fn wait_port_free(&self, _paths: &Paths, _cfg: &Value, _timeout_secs: f64) -> bool {
        *self.wait_port_calls.borrow_mut() += 1;
        let mut q = self.wait_port_results.borrow_mut();
        if q.is_empty() {
            true
        } else {
            q.remove(0)
        }
    }

    fn post_start(
        &self,
        _paths: &Paths,
        cfg: &Value,
        opts: &PostStartOptions,
    ) -> PostStartResult {
        self.post_calls
            .borrow_mut()
            .push((cfg.clone(), opts.clone()));
        if let Some(e) = &self.post_error {
            return PostStartResult {
                tun_ok: false,
                sysproxy: String::new(),
                delay: None,
                error: Some(e.clone()),
            };
        }
        let mut q = self.post_results.borrow_mut();
        if q.is_empty() {
            PostStartResult {
                tun_ok: true,
                sysproxy: "kept".to_string(),
                delay: None,
                error: None,
            }
        } else {
            q.remove(0)
        }
    }

    fn sysproxy_off(&self, _paths: &Paths, quiet: bool) {
        self.sysproxy_off_calls.borrow_mut().push(quiet);
    }

    fn dns_override_off(&self, _paths: &Paths, quiet: bool) {
        self.dns_override_off_calls.borrow_mut().push(quiet);
    }

    fn utun_ready(&self) -> bool {
        self.utun_ready
    }

    fn core_exists(&self, _paths: &Paths, _cfg: &Value) -> bool {
        self.core_exists
    }

    fn record_applied(
        &self,
        paths: &Paths,
        cfg: &Value,
        config_path: Option<&Path>,
    ) -> Option<Value> {
        self.record_calls
            .borrow_mut()
            .push((cfg.clone(), config_path.map(|p| p.to_path_buf())));
        record_applied_real(paths, cfg, config_path, self)
    }

    fn prepared_restart(
        &self,
        paths: &Paths,
        cfg: &Value,
        opts: &RestartOptions,
    ) -> RestartResult {
        if let Some(r) = &self.prepared_result {
            return r.clone();
        }
        proxyctl_core::apply::prepared_restart_with_env(paths, cfg, opts, self)
    }
}
