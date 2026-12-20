//! 配置 diff、应用快照、热应用、预检重启与回滚。

use crate::clash;
use crate::config::{
    active_node, api_secret, core_path, core_version_tuple, eff_api_port, eff_port, load_cfg,
    or_default_string, pretty_json, truthy, tun_configured, value_to_i64, value_to_string,
};
use crate::io_utils::{atomic_write, ensure_no_symlink, ensure_no_symlink_checked, run_cmd, secure_write, sha256_text};
use crate::log_parse;
use crate::paths::Paths;
use crate::render::{
    domains_of, dynamic_rule_sets, render_config, render_rule_files, ruleset_path, write_config,
    RULE_FILE_ORDER, RS_AI, RS_DIRECT, RS_PROXY,
};
use chrono::Local;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const COLD_SECTIONS: &[(&str, &str)] = &[
    ("log", "日志级别 / 格式"),
    ("dns", "DNS 服务器与规则骨架"),
    ("inbounds", "入站端口 / TUN"),
    ("outbounds", "节点定义"),
    ("route.rules", "分流规则骨架"),
    ("route.rule_set", "规则集定义"),
    ("experimental", "实验特性（缓存 / clash API）"),
];

pub fn apply_label(key: &str) -> String {
    COLD_SECTIONS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| (*v).to_string())
        .unwrap_or_else(|| key.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ColdChange {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffPlan {
    pub baseline: bool,
    #[serde(default)]
    pub hot: Vec<String>,
    #[serde(default)]
    pub cold: Vec<ColdChange>,
    #[serde(default)]
    pub wanted_active: String,
    pub new: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<Value>,
    #[serde(default)]
    pub shas: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppliedStatus {
    pub at: Option<String>,
    pub pid: Option<i64>,
    #[serde(default)]
    pub core_version: String,
    #[serde(default)]
    pub cold: Vec<ColdChange>,
    #[serde(default)]
    pub drift: Vec<String>,
    #[serde(default)]
    pub baseline: bool,
}

impl Default for AppliedStatus {
    fn default() -> Self {
        Self {
            at: None,
            pid: None,
            core_version: String::new(),
            cold: Vec::new(),
            drift: Vec::new(),
            baseline: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub pid: Option<i64>,
    #[serde(default)]
    pub applied: Vec<String>,
    #[serde(default)]
    pub hot: bool,
    #[serde(default)]
    pub needs_restart: bool,
    #[serde(default)]
    pub cold: Vec<ColdChange>,
    #[serde(default)]
    pub cold_keys: Vec<String>,
    #[serde(default)]
    pub restarted: bool,
    #[serde(default)]
    pub downtime_ms: Option<i64>,
    #[serde(default)]
    pub active: Option<String>,
    #[serde(default)]
    pub config: String,
    #[serde(default)]
    pub tun: bool,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub code: i32,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub written: bool,
}

impl ApplyResult {
    pub fn new(paths: &Paths, cfg: &Value, dry: bool) -> Self {
        Self {
            ok: true,
            pid: None,
            applied: Vec::new(),
            hot: false,
            needs_restart: false,
            cold: Vec::new(),
            cold_keys: Vec::new(),
            restarted: false,
            downtime_ms: None,
            active: None,
            config: paths.config_json().to_string_lossy().to_string(),
            tun: tun_configured(cfg),
            detail: String::new(),
            dry_run: dry,
            code: 0,
            state: "ok".to_string(),
            written: false,
        }
    }

    pub fn exit_code(&self) -> i32 {
        self.code
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RestartResult {
    pub ok: bool,
    pub state: String,
    pub detail: String,
    pub downtime_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostStartOptions {
    pub sysproxy: String,
    pub do_test: bool,
    pub tun_strict: bool,
    pub announce: bool,
    pub port: Option<u16>,
    pub api_port: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PostStartResult {
    #[serde(default)]
    pub tun_ok: bool,
    #[serde(default)]
    pub sysproxy: String,
    #[serde(default)]
    pub delay: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RestartOptions {
    pub quiet: bool,
    pub do_test: bool,
    pub pre_olds: Option<BTreeMap<String, Option<String>>>,
    pub sysproxy_mode: Option<String>,
}

impl Default for RestartOptions {
    fn default() -> Self {
        Self {
            quiet: false,
            do_test: true,
            pre_olds: None,
            sysproxy_mode: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ApplyOptions {
    pub dry: bool,
    pub want_restart: bool,
    pub do_test: bool,
    pub quiet: bool,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self {
            dry: false,
            want_restart: false,
            do_test: true,
            quiet: false,
        }
    }
}

/// 外部副作用抽象：真实环境用 RealEnv，测试可替换全部内核/API/系统调用。
pub trait ApplyEnv {
    fn running_pid(&self, paths: &Paths) -> Option<i64> {
        real_running_pid(paths)
    }
    fn check_rendered(&self, paths: &Paths, cfg: &Value) -> (bool, String) {
        check_rendered(paths, cfg)
    }
    fn validate_ruleset_file(&self, paths: &Paths, cfg: &Value, tag: &str, text: &str) -> (bool, String) {
        validate_ruleset_file(paths, cfg, tag, text)
    }
    fn wait_ruleset_reload(
        &self,
        paths: &Paths,
        tags: &[String],
        offset: u64,
        timeout_secs: f64,
    ) -> BTreeMap<String, String> {
        wait_ruleset_reload_with(paths, tags, offset, timeout_secs, self)
    }
    fn live_active(&self, paths: &Paths, cfg: &Value) -> Option<String> {
        clash::live_active(paths, Some(cfg))
    }
    fn switch_active(&self, paths: &Paths, cfg: &Value, target: &str) -> Result<(), String> {
        clash::api_put(
            paths,
            "/proxies/proxy",
            &json!({"name": target}),
            Some(eff_api_port(paths, cfg)),
            6,
            None,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }
    fn reload_effect_mismatch(&self, paths: &Paths, cfg: &Value) -> Option<String> {
        clash::reload_effect_mismatch(paths, cfg, Some(eff_api_port(paths, cfg)))
    }
    fn pid_start_epoch(&self, pid: i64) -> Option<f64> {
        real_pid_start_epoch(pid)
    }
    fn is_root(&self) -> bool {
        unsafe { libc::geteuid() == 0 }
    }
    fn start_core_try(
        &self,
        paths: &Paths,
        cfg: &Value,
        config_path: &Path,
        quiet: bool,
    ) -> (bool, String) {
        real_start_core_try(paths, cfg, config_path, quiet)
    }
    fn stop_core(
        &self,
        paths: &Paths,
        quiet: bool,
        clear_active: bool,
        strict: bool,
    ) -> Result<(), String> {
        real_stop_core(paths, quiet, clear_active, strict)
    }
    fn wait_port_free(&self, paths: &Paths, cfg: &Value, timeout_secs: f64) -> bool {
        real_wait_port_free(paths, cfg, timeout_secs)
    }
    fn post_start(&self, paths: &Paths, cfg: &Value, opts: &PostStartOptions) -> PostStartResult {
        let _ = (paths, cfg, opts);
        PostStartResult {
            tun_ok: true,
            sysproxy: "kept".to_string(),
            delay: None,
            error: None,
        }
    }
    fn sysproxy_off(&self, paths: &Paths, quiet: bool) {
        let _ = (paths, quiet);
    }
    fn dns_override_off(&self, paths: &Paths, quiet: bool) {
        let _ = (paths, quiet);
    }
    fn utun_ready(&self) -> bool {
        false
    }
    fn core_exists(&self, paths: &Paths, cfg: &Value) -> bool {
        core_path(paths, cfg).exists()
    }
    fn record_applied(
        &self,
        paths: &Paths,
        cfg: &Value,
        config_path: Option<&Path>,
    ) -> Option<Value> {
        record_applied_real(paths, cfg, config_path, self)
    }
    fn prepared_restart(
        &self,
        paths: &Paths,
        cfg: &Value,
        opts: &RestartOptions,
    ) -> RestartResult {
        prepared_restart_with_env(paths, cfg, opts, self)
    }
}

pub struct RealEnv;
impl ApplyEnv for RealEnv {}

// ------------------------------------------------------------------ canon / sections

pub fn canon(obj: &Value) -> String {
    match obj {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        Value::Array(a) => {
            let parts: Vec<String> = a.iter().map(canon).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string()),
                        canon(&m[*k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

pub fn section<'a>(conf: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = conf;
    for part in path.split('.') {
        match cur {
            Value::Object(m) => cur = m.get(part)?,
            _ => return None,
        }
    }
    Some(cur)
}

fn plan_section(conf: &Value, key: &str) -> String {
    let val = section(conf, key).cloned().unwrap_or(Value::Null);
    if key == "outbounds" {
        if let Value::Array(items) = &val {
            let clean: Vec<Value> = items
                .iter()
                .map(|ob| {
                    if ob.get("type").and_then(|v| v.as_str()) == Some("selector") {
                        if let Value::Object(m) = ob {
                            let mut m2 = m.clone();
                            m2.remove("default");
                            Value::Object(m2)
                        } else {
                            ob.clone()
                        }
                    } else {
                        ob.clone()
                    }
                })
                .collect();
            return canon(&Value::Array(clean));
        }
    }
    canon(&val)
}

fn remove_path(rem: &mut Value, parts: &[&str]) {
    if parts.is_empty() {
        return;
    }
    if let Value::Object(m) = rem {
        if parts.len() == 1 {
            m.remove(parts[0]);
            return;
        }
        if let Some(child) = m.get_mut(parts[0]) {
            remove_path(child, &parts[1..]);
        }
    }
}

fn uncovered(conf: &Value) -> Value {
    let mut rem = if conf.is_object() {
        conf.clone()
    } else {
        json!({})
    };
    for (k, _) in COLD_SECTIONS {
        let parts: Vec<&str> = k.split('.').collect();
        remove_path(&mut rem, &parts);
    }
    rem
}

// ------------------------------------------------------------------ ports / tags

pub fn domains_for_tag(cfg: &Value, tag: &str) -> Vec<String> {
    if tag == RS_PROXY {
        return domains_of(cfg, "proxy_domains");
    }
    if tag == RS_DIRECT {
        return domains_of(cfg, "direct_domains");
    }
    if tag == RS_AI {
        return domains_of(cfg, "ai_domains");
    }
    Vec::new()
}

/// 从一份真实的 sing-box 配置里解析 (mixed_port, api_port, listen, tun)。
pub fn conf_ports(conf: &Value) -> (Option<u16>, Option<u16>, Option<String>, bool) {
    let mut mixed = None;
    let mut api = None;
    let mut listen = None;
    let mut tun = false;
    if let Some(inbounds) = conf.get("inbounds").and_then(|v| v.as_array()) {
        for ib in inbounds {
            if !ib.is_object() {
                continue;
            }
            match ib.get("type").and_then(|v| v.as_str()) {
                Some("mixed") => {
                    if let Some(l) = ib.get("listen").and_then(|v| v.as_str()) {
                        if !l.is_empty() {
                            listen = Some(l.to_string());
                        }
                    }
                    if let Some(p) = ib.get("listen_port").and_then(value_to_i64) {
                        if p > 0 && p <= u16::MAX as i64 {
                            mixed = Some(p as u16);
                        }
                    }
                }
                Some("tun") => tun = true,
                _ => {}
            }
        }
    }
    let ext = conf
        .get("experimental")
        .and_then(|e| e.get("clash_api"))
        .and_then(|c| c.get("external_controller"))
        .map(value_to_string)
        .unwrap_or_default();
    if let Some((_, port)) = ext.rsplit_once(':') {
        if let Ok(p) = port.trim().parse::<u16>() {
            api = Some(p);
        }
    }
    (mixed, api, listen, tun)
}

pub fn cfg_for_conf(cfg: &Value, conf: &Value) -> Value {
    let mut out = cfg.clone();
    let (mixed, api, listen, conf_tun) = conf_ports(conf);
    if !out.is_object() {
        out = json!({});
    }
    if !out.get("client").map(|v| v.is_object()).unwrap_or(false) {
        out["client"] = json!({});
    }
    if let Some(l) = listen {
        if !l.is_empty() {
            out["client"]["listen"] = json!(l);
        }
    }
    if let Some(m) = mixed {
        out["client"]["mixed_port"] = json!(m);
    }
    if let Some(a) = api {
        out["client"]["api_port"] = json!(a);
    }
    if !out["client"].get("tun").map(|v| v.is_object()).unwrap_or(false) {
        out["client"]["tun"] = json!({});
    }
    out["client"]["tun"]["enabled"] = json!(conf_tun);
    let active = clash::config_active(conf);
    if !active.is_empty() {
        out["active"] = json!(active);
    } else if out.get("active").is_none() {
        out["active"] = Value::Null;
    }
    out
}

// ------------------------------------------------------------------ applied snapshot

fn snapshot_rule_files(paths: &Paths, cfg: &Value) -> BTreeMap<String, Option<String>> {
    let mut olds = BTreeMap::new();
    for (tag, (path, _text)) in render_rule_files(paths, cfg) {
        let old = if path.exists() {
            fs::read(&path)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).to_string())
        } else {
            None
        };
        olds.insert(tag, old);
    }
    olds
}

pub fn record_applied_real<E: ApplyEnv + ?Sized>(
    paths: &Paths,
    cfg: &Value,
    config_path: Option<&Path>,
    env: &E,
) -> Option<Value> {
    let path = config_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| paths.config_json());
    let text = fs::read_to_string(&path).ok()?;
    let conf: Value = serde_json::from_str(&text).ok()?;
    let (mixed_o, api_o, listen_o, tun) = conf_ports(&conf);
    let mixed = mixed_o.unwrap_or_else(|| eff_port(paths, cfg));
    let api = api_o.unwrap_or_else(|| eff_api_port(paths, cfg));
    let listen = listen_o.unwrap_or_else(|| {
        or_default_string(
            cfg.get("client").and_then(|c| c.get("listen")),
            "127.0.0.1",
        )
    });
    let active = {
        let a = clash::config_active(&conf);
        if !a.is_empty() {
            a
        } else if cfg
            .get("nodes")
            .and_then(|v| v.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false)
        {
            active_node(paths, cfg)
                .and_then(|n| n.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        }
    };
    let core_version = core_version_tuple(paths, cfg)
        .map(|(a, b, c)| format!("{a}.{b}.{c}"))
        .unwrap_or_default();
    let mut rulesets = Map::new();
    for (tag, (p, rendered)) in render_rule_files(paths, cfg) {
        let body = fs::read_to_string(&p).unwrap_or(rendered);
        rulesets.insert(
            tag,
            json!({"sha": sha256_text(&body), "path": p.to_string_lossy()}),
        );
    }
    let data = json!({
        "version": 1,
        "at": Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
        "pid": env.running_pid(paths),
        "core": core_path(paths, cfg).to_string_lossy(),
        "core_version": core_version,
        "mixed_port": mixed,
        "api_port": api,
        "listen": listen,
        "tun": tun,
        "active": active,
        "config_sha": sha256_text(&text),
        "rulesets": Value::Object(rulesets),
    });
    if let Err(e) = secure_write(&paths.applied_config_json(), text.as_bytes()) {
        eprintln!("记录应用状态失败（apply 会退化）：{e}");
        return None;
    }
    if let Err(e) = secure_write(
        &paths.applied_json(),
        pretty_json(&data).as_bytes(),
    ) {
        eprintln!("记录应用状态失败（apply 会退化）：{e}");
        return None;
    }
    Some(data)
}

pub fn record_applied(
    paths: &Paths,
    cfg: &Value,
    config_path: Option<&Path>,
    env: &dyn ApplyEnv,
) -> Option<Value> {
    env.record_applied(paths, cfg, config_path)
}

pub fn clear_applied(paths: &Paths) {
    for p in [paths.applied_json(), paths.applied_config_json()] {
        let _ = fs::remove_file(p);
    }
}

pub fn load_applied(paths: &Paths) -> Option<Value> {
    let text = fs::read_to_string(paths.applied_json()).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    if !data.is_object() {
        return None;
    }
    if let Some(sha) = data.get("config_sha").and_then(|v| v.as_str()) {
        if !sha.is_empty() {
            let body = fs::read_to_string(paths.applied_config_json()).ok()?;
            if sha256_text(&body) != sha {
                return None;
            }
        }
    }
    Some(data)
}

pub fn applied_config(paths: &Paths) -> Option<Value> {
    let text = fs::read_to_string(paths.applied_config_json()).ok()?;
    serde_json::from_str(&text).ok()
}

// ------------------------------------------------------------------ diff

pub fn diff_plan(paths: &Paths, cfg: &Value, env: &dyn ApplyEnv) -> DiffPlan {
    let applied = load_applied(paths);
    let old = applied_config(paths);
    let new = render_config(paths, cfg).unwrap_or(Value::Null);
    let wanted_active = clash::config_active(&new);
    let mut plan = DiffPlan {
        baseline: false,
        hot: Vec::new(),
        cold: Vec::new(),
        wanted_active,
        new: new.clone(),
        old: None,
        shas: BTreeMap::new(),
    };
    let (applied, old) = match (applied, old) {
        (Some(a), Some(o)) => (a, o),
        _ => {
            plan.baseline = true;
            return plan;
        }
    };
    plan.old = Some(old.clone());
    for (k, _label) in COLD_SECTIONS {
        if plan_section(&old, k) != plan_section(&new, k) {
            plan.cold.push(ColdChange {
                key: (*k).to_string(),
                label: apply_label(k),
            });
        }
    }
    if canon(&uncovered(&old)) != canon(&uncovered(&new)) {
        plan.cold.push(ColdChange {
            key: "other".to_string(),
            label: "其他配置".to_string(),
        });
    }
    let files = render_rule_files(paths, cfg);
    let shas: BTreeMap<String, String> = files
        .iter()
        .map(|(tag, (_p, t))| (tag.clone(), sha256_text(t)))
        .collect();
    let prev = applied.get("rulesets").and_then(|v| v.as_object());
    let dynamic = dynamic_rule_sets(paths, cfg);
    for tag in RULE_FILE_ORDER {
        let Some(sha) = shas.get(*tag) else { continue };
        let prev_sha = prev
            .and_then(|m| m.get(*tag))
            .and_then(|v| v.get("sha"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if prev_sha == sha {
            continue;
        }
        if !dynamic && tag.starts_with("pc-") {
            plan.cold.push(ColdChange {
                key: "rulesets".to_string(),
                label: "分流名单（内核太老，需重启）".to_string(),
            });
            continue;
        }
        plan.hot.push((*tag).to_string());
    }
    let live = env.live_active(paths, cfg);
    if !plan.wanted_active.is_empty() {
        if let Some(l) = live {
            if l != plan.wanted_active {
                plan.hot.push("active".to_string());
            }
        }
    }
    plan.shas = shas;
    plan
}

pub fn baseline_from_running(
    paths: &Paths,
    cfg: &Value,
    persist: bool,
    env: &dyn ApplyEnv,
) -> Option<Value> {
    let pid = env.running_pid(paths)?;
    let conf_path = paths.config_json();
    if !conf_path.exists() {
        return None;
    }
    let t_pid = env.pid_start_epoch(pid)?;
    let meta = fs::metadata(&conf_path).ok()?;
    let t_conf = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    if t_conf > t_pid + 1.0 {
        return None;
    }
    if env.reload_effect_mismatch(paths, cfg).is_some() {
        return None;
    }
    if !persist {
        let text = fs::read_to_string(&conf_path).ok()?;
        let conf_obj: Value = serde_json::from_str(&text).ok()?;
        let active = clash::config_active(&conf_obj);
        return Some(json!({
            "version": 1,
            "assumed": true,
            "active": active,
            "pid": pid,
        }));
    }
    let mut data = record_applied(paths, cfg, Some(&conf_path), env)?;
    if let Value::Object(m) = &mut data {
        m.insert("assumed".to_string(), Value::Bool(true));
    }
    if let Err(e) = secure_write(&paths.applied_json(), pretty_json(&data).as_bytes()) {
        eprintln!("记录应用状态失败（apply 会退化）：{e}");
        return None;
    }
    Some(data)
}

// ------------------------------------------------------------------ ruleset validation

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn validate_ruleset_file(
    paths: &Paths,
    cfg: &Value,
    tag: &str,
    text: &str,
) -> (bool, String) {
    let core = core_path(paths, cfg);
    if !core.exists() {
        return (false, format!("内核不存在：{}", core.display()));
    }
    let nonce: u64 = rand::random();
    let tmp = std::env::temp_dir().join(format!("pc-rs-{}-{}", std::process::id(), nonce));
    if let Err(e) = fs::create_dir_all(&tmp) {
        return (false, format!("创建临时目录失败：{e}"));
    }
    let _guard = TempDirGuard(tmp.clone());
    let src = tmp.join(format!("{tag}.json"));
    let srs = tmp.join(format!("{tag}.srs"));
    if let Err(e) = fs::write(&src, text) {
        return (false, format!("写临时规则集失败：{e}"));
    }
    let core_s = core.to_string_lossy().to_string();
    let (rc, o) = run_cmd(
        &[
            core_s.clone(),
            "rule-set".to_string(),
            "compile".to_string(),
            src.to_string_lossy().to_string(),
            "-o".to_string(),
            srs.to_string_lossy().to_string(),
        ],
        20,
    );
    if rc != 0 {
        return (false, o.trim().chars().take(400).collect());
    }
    let ds = domains_for_tag(cfg, tag);
    if ds.is_empty() {
        return (true, String::new());
    }
    let d = &ds[0];
    let probes = [
        (d.clone(), true),
        (format!("www.{d}"), true),
        (format!("not{d}"), false),
    ];
    for (dom, want_hit) in probes {
        let (rc2, o2) = run_cmd(
            &[
                core_s.clone(),
                "rule-set".to_string(),
                "match".to_string(),
                "-f".to_string(),
                "source".to_string(),
                src.to_string_lossy().to_string(),
                dom.clone(),
            ],
            15,
        );
        let hit = rc2 == 0 && o2.contains("match rules.");
        if hit != want_hit {
            return (
                false,
                format!("匹配自检失败：{dom} 期望{}", if want_hit { "命中" } else { "不命中" }),
            );
        }
    }
    (true, String::new())
}

static RELOAD_ERR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"reload rule-set (\S+?):\s*(.*)").unwrap());

pub fn wait_ruleset_reload_with<E: ApplyEnv + ?Sized>(
    paths: &Paths,
    tags: &[String],
    offset: u64,
    timeout_secs: f64,
    env: &E,
) -> BTreeMap<String, String> {
    let tag_set: std::collections::BTreeSet<&str> = tags.iter().map(|s| s.as_str()).collect();
    let was_running = env.running_pid(paths).is_some();
    let mut errs: BTreeMap<String, String> = BTreeMap::new();
    let log_path = paths.singbox_log();
    let (mut inode, mut size) = match fs::metadata(&log_path) {
        Ok(st) => (Some(st.ino()), st.len()),
        Err(_) => (None, offset),
    };
    let mut offset = if size < offset { 0 } else { offset };
    if size < offset {
        size = offset;
    }
    let end = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.0));
    while Instant::now() < end {
        let st = match fs::metadata(&log_path) {
            Ok(s) => s,
            Err(_) => break,
        };
        if Some(st.ino()) != inode || st.len() < size {
            offset = 0;
            inode = Some(st.ino());
        }
        size = st.len();
        if let Ok(mut f) = File::open(&log_path) {
            if f.seek(SeekFrom::Start(offset)).is_ok() {
                let mut buf = Vec::new();
                if f.read_to_end(&mut buf).is_ok() {
                    let text = String::from_utf8_lossy(&buf);
                    for line in text.lines() {
                        if let Some(m) = RELOAD_ERR_RE.captures(line) {
                            let tag = m.get(1).map(|x| x.as_str()).unwrap_or("");
                            if tag_set.contains(tag) && !errs.contains_key(tag) {
                                let why: String =
                                    m.get(2).map(|x| x.as_str()).unwrap_or("").chars().take(300).collect();
                                errs.insert(tag.to_string(), why);
                            }
                        }
                    }
                }
            }
        }
        if errs.len() >= tag_set.len() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if was_running && env.running_pid(paths).is_none() {
        for tag in tags {
            errs.entry(tag.clone())
                .or_insert_with(|| "内核在换载期间退出（看 proxyctl log）".to_string());
        }
    }
    errs
}

pub fn wait_ruleset_reload(
    paths: &Paths,
    tags: &[String],
    offset: u64,
    timeout_secs: f64,
    env: &dyn ApplyEnv,
) -> BTreeMap<String, String> {
    env.wait_ruleset_reload(paths, tags, offset, timeout_secs)
}

// ------------------------------------------------------------------ hot apply

pub type HotApplyResult = (bool, Vec<String>, String);

fn restore_old_files(paths: &Paths, olds: &BTreeMap<String, Option<String>>, tags: &[String]) {
    for tag in tags {
        let path = ruleset_path(paths, tag);
        match olds.get(tag) {
            Some(Some(old)) => {
                let _ = atomic_write(&path, old.as_bytes(), 0o600);
            }
            _ => {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

pub fn hot_apply(
    paths: &Paths,
    cfg: &Value,
    plan: &DiffPlan,
    env: &dyn ApplyEnv,
) -> HotApplyResult {
    let mut ok_done: Vec<String> = Vec::new();
    let files = render_rule_files(paths, cfg);
    let tags: Vec<String> = plan
        .hot
        .iter()
        .filter(|t| files.contains_key(*t))
        .cloned()
        .collect();
    let mut olds: BTreeMap<String, Option<String>> = BTreeMap::new();
    for tag in &tags {
        let (path, text) = &files[tag];
        let old = if path.exists() {
            fs::read(path)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).to_string())
        } else {
            None
        };
        olds.insert(tag.clone(), old);
        let (okc, why) = env.validate_ruleset_file(paths, cfg, tag, text);
        if !okc {
            return (
                false,
                ok_done,
                format!("规则集 {tag} 预检失败：{why}"),
            );
        }
    }
    let offset = log_parse::log_size(paths);
    let mut written: Vec<String> = Vec::new();
    for tag in &tags {
        let (path, text) = &files[tag];
        if let Err(e) = atomic_write(path, text.as_bytes(), 0o600) {
            restore_old_files(paths, &olds, &written);
            return (
                false,
                ok_done,
                format!("写规则集失败（已回滚已写的文件）：{e}"),
            );
        }
        written.push(tag.clone());
    }
    if !tags.is_empty() {
        let errs = env.wait_ruleset_reload(paths, &tags, offset, 0.8);
        if !errs.is_empty() {
            restore_old_files(paths, &olds, &tags);
            let detail = errs
                .iter()
                .map(|(t, w)| format!("{t}: {w}"))
                .collect::<Vec<_>>()
                .join("；");
            return (false, ok_done, format!("内核拒绝了规则集：{detail}"));
        }
        ok_done.extend(tags.iter().cloned());
    }
    if plan.hot.iter().any(|t| t == "active") {
        let wanted = plan.wanted_active.clone();
        if let Err(e) = env.switch_active(paths, cfg, &wanted) {
            if !tags.is_empty() {
                patch_applied(paths, cfg, &tags, None);
            }
            return (false, ok_done, format!("切换节点失败：{e}"));
        }
        let now = env.live_active(paths, cfg);
        if now.as_deref() != Some(wanted.as_str()) {
            if !tags.is_empty() {
                patch_applied(paths, cfg, &tags, None);
            }
            return (
                false,
                ok_done,
                format!(
                    "切换未生效（当前 {}，期望 {}）",
                    now.unwrap_or_else(|| "None".to_string()),
                    wanted
                ),
            );
        }
        ok_done.push("active".to_string());
    }
    (true, ok_done, String::new())
}

pub fn patch_applied(
    paths: &Paths,
    cfg: &Value,
    hot_tags: &[String],
    active: Option<&str>,
) {
    let Some(mut data) = load_applied(paths) else {
        return;
    };
    let shas: BTreeMap<String, String> = render_rule_files(paths, cfg)
        .iter()
        .map(|(tag, (_p, t))| (tag.clone(), sha256_text(t)))
        .collect();
    if !data.get("rulesets").map(|v| v.is_object()).unwrap_or(false) {
        data["rulesets"] = json!({});
    }
    if let Some(rs) = data.get_mut("rulesets").and_then(|v| v.as_object_mut()) {
        for tag in hot_tags {
            if let Some(sha) = shas.get(tag) {
                rs.insert(
                    tag.clone(),
                    json!({
                        "sha": sha,
                        "path": ruleset_path(paths, tag).to_string_lossy(),
                    }),
                );
            }
        }
    }
    if let Some(a) = active {
        if !a.is_empty() {
            data["active"] = json!(a);
        }
    }
    data["hot_at"] = json!(Local::now().format("%Y-%m-%dT%H:%M:%S").to_string());
    let _ = secure_write(&paths.applied_json(), pretty_json(&data).as_bytes());
}

pub fn ensure_rule_files(paths: &Paths, cfg: &Value) {
    for (_tag, (path, text)) in render_rule_files(paths, cfg) {
        if !path.exists() {
            let _ = atomic_write(&path, text.as_bytes(), 0o600);
        }
    }
}

pub fn check_config(paths: &Paths, cfg: &Value) -> (bool, String) {
    let core = core_path(paths, cfg);
    if !core.exists() {
        return (false, format!("内核不存在：{}（跑 proxyctl setup）", core.display()));
    }
    let path = match write_config(paths, cfg) {
        Ok(p) => p,
        Err(e) => return (false, e.to_string()),
    };
    let (rc, o) = run_cmd(
        &[
            core.to_string_lossy().to_string(),
            "check".to_string(),
            "-c".to_string(),
            path.to_string_lossy().to_string(),
        ],
        20,
    );
    (rc == 0, o)
}

pub fn check_rendered(paths: &Paths, cfg: &Value) -> (bool, String) {
    let core = core_path(paths, cfg);
    if !core.exists() {
        return (false, format!("内核不存在：{}（跑 proxyctl setup）", core.display()));
    }
    let tmp = paths.runtime_dir().join(".config.check.json");
    let conf = match render_config(paths, cfg) {
        Ok(c) => c,
        Err(e) => return (false, e.to_string()),
    };
    if let Err(e) = secure_write(&tmp, pretty_json(&conf).as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return (false, e.to_string());
    }
    let (rc, o) = run_cmd(
        &[
            core.to_string_lossy().to_string(),
            "check".to_string(),
            "-c".to_string(),
            tmp.to_string_lossy().to_string(),
        ],
        20,
    );
    let _ = fs::remove_file(&tmp);
    (rc == 0, o)
}

pub fn restore_rule_files(paths: &Paths, olds: &BTreeMap<String, Option<String>>) {
    for tag in RULE_FILE_ORDER {
        let path = ruleset_path(paths, tag);
        match olds.get(*tag) {
            Some(Some(old)) => {
                let _ = atomic_write(&path, old.as_bytes(), 0o600);
            }
            _ => {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

pub fn applied_status(paths: &Paths, cfg: &Value, env: &dyn ApplyEnv) -> AppliedStatus {
    let mut out = AppliedStatus::default();
    let applied = load_applied(paths);
    if applied.is_none() || applied_config(paths).is_none() {
        out.cold = vec![ColdChange {
            key: "baseline".to_string(),
            label: "缺少应用快照，需要重启一次建立基线".to_string(),
        }];
        return out;
    }
    let applied = applied.unwrap();
    out.at = applied
        .get("at")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    out.pid = applied.get("pid").and_then(value_to_i64);
    out.core_version = applied
        .get("core_version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    out.baseline = false;
    let plan = diff_plan(paths, cfg, env);
    out.cold = plan.cold;
    out.drift = plan.hot.iter().filter(|t| *t != "active").cloned().collect();
    if plan.hot.iter().any(|t| t == "active") {
        out.drift.push("active".to_string());
    }
    out
}

// ------------------------------------------------------------------ apply lock

pub struct ApplyLock {
    _file: File,
}

impl ApplyLock {
    pub fn acquire(paths: &Paths, timeout_secs: f64) -> Result<Self, String> {
        let runtime = paths.runtime_dir();
        if let Err(e) = fs::create_dir_all(&runtime) {
            return Err(format!("无法打开 apply 锁：{e}"));
        }
        if let Err(e) = ensure_no_symlink_checked(&runtime, "runtime 目录") {
            return Err(format!("无法打开 apply 锁：{e}"));
        }
        let lock_path = paths.apply_lock();
        if let Err(e) = ensure_no_symlink(&lock_path) {
            return Err(format!("无法打开 apply 锁：{e}"));
        }
        let file = match OpenOptions::new()
            .write(true)
            .create(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&lock_path)
        {
            Ok(f) => f,
            Err(e) => return Err(format!("无法打开 apply 锁：{e}")),
        };
        crate::io_utils::handback(&lock_path);
        use std::os::unix::io::AsRawFd;
        let end = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.0));
        loop {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            if Instant::now() >= end {
                return Err("另一个 apply 正在执行".to_string());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

// ------------------------------------------------------------------ prepared restart

fn sp_mode(sysproxy_mode: Option<&str>, same_net: bool) -> String {
    match sysproxy_mode {
        Some("on") => "on".to_string(),
        Some("off") => "off".to_string(),
        _ => {
            if same_net {
                "keep".to_string()
            } else {
                "auto".to_string()
            }
        }
    }
}

fn restart_rollback<E: ApplyEnv + ?Sized>(
    paths: &Paths,
    cfg: &Value,
    mut res: RestartResult,
    olds: &BTreeMap<String, Option<String>>,
    old_text: Option<String>,
    old_tun: bool,
    sysproxy_mode: Option<&str>,
    detail: &str,
    env: &E,
) -> RestartResult {
    let _ = env.stop_core(paths, true, false, false);
    let _ = env.wait_port_free(paths, cfg, 2.0);
    clear_applied(paths);
    restore_rule_files(paths, olds);
    let Some(old_text) = old_text else {
        env.sysproxy_off(paths, true);
        res.state = "failed".to_string();
        res.detail = format!("{detail}\n  没有旧配置可回滚，内核当前未运行（系统代理已关）");
        return res;
    };
    let rollback_path = paths.runtime_dir().join("rollback-config.json");
    if let Err(e) = secure_write(&rollback_path, old_text.as_bytes()) {
        env.sysproxy_off(paths, true);
        res.state = "failed".to_string();
        res.detail = format!("{detail}\n  写回滚配置失败：{e}");
        return res;
    }
    let (ok_rb, detail_rb) = env.start_core_try(paths, cfg, &rollback_path, true);
    if !ok_rb {
        env.sysproxy_off(paths, true);
        res.state = "failed".to_string();
        res.detail = format!(
            "{detail}\n  回滚启动也失败：{detail_rb}\n  内核当前未运行（系统代理已关）"
        );
        return res;
    }
    let old_conf: Value = serde_json::from_str(&old_text).unwrap_or_else(|_| json!({}));
    let old_cfg = cfg_for_conf(cfg, &old_conf);
    env.record_applied(paths, &old_cfg, Some(&rollback_path));
    let (old_mixed, old_api, _l, old_is_tun) = conf_ports(&old_conf);
    if old_is_tun {
        let sp = if sysproxy_mode == Some("keep") {
            "keep"
        } else {
            "auto"
        };
        env.post_start(
            paths,
            &old_cfg,
            &PostStartOptions {
                sysproxy: sp.to_string(),
                do_test: false,
                tun_strict: false,
                announce: false,
                port: old_mixed,
                api_port: old_api,
            },
        );
        if sysproxy_mode != Some("keep") {
            env.sysproxy_off(paths, true);
        }
    } else {
        let sp = if old_tun && sysproxy_mode != Some("off") {
            "keep"
        } else {
            "auto"
        };
        env.post_start(
            paths,
            &old_cfg,
            &PostStartOptions {
                sysproxy: sp.to_string(),
                do_test: false,
                tun_strict: false,
                announce: false,
                port: old_mixed,
                api_port: old_api,
            },
        );
    }
    if let Err(e) = secure_write(&paths.config_json(), old_text.as_bytes()) {
        eprintln!("旧配置写回 runtime/config.json 失败：{e}");
    }
    let _ = fs::remove_file(&rollback_path);
    res.state = "rolled_back".to_string();
    res.detail = format!("{detail}\n  已回滚到旧配置并重新启动");
    res
}

pub fn prepared_restart_with_env<E: ApplyEnv + ?Sized>(
    paths: &Paths,
    cfg: &Value,
    opts: &RestartOptions,
    env: &E,
) -> RestartResult {
    let mut res = RestartResult {
        ok: false,
        state: "error".to_string(),
        detail: String::new(),
        downtime_ms: None,
    };
    if !env.core_exists(paths, cfg) {
        res.detail = format!(
            "内核不存在：{}（跑 proxyctl setup）",
            core_path(paths, cfg).display()
        );
        return res;
    }
    let applied = load_applied(paths).unwrap_or_else(|| json!({}));
    let olds = opts
        .pre_olds
        .clone()
        .unwrap_or_else(|| snapshot_rule_files(paths, cfg));
    let mut old_text: Option<String> = None;
    for p in [paths.applied_config_json(), paths.config_json()] {
        if let Ok(t) = fs::read_to_string(&p) {
            old_text = Some(t);
            break;
        }
    }
    let (okc, why) = env.check_rendered(paths, cfg);
    if !okc {
        res.detail = format!(
            "配置校验失败（内核没动）：\n{}",
            why.trim().chars().take(800).collect::<String>()
        );
        return res;
    }
    let old_tun = if applied.get("tun").is_some() {
        truthy(applied.get("tun"))
    } else {
        tun_configured(cfg) || env.utun_ready()
    };
    let same_net = applied.get("mixed_port").and_then(value_to_i64)
        == Some(eff_port(paths, cfg) as i64)
        && truthy(applied.get("tun")) == tun_configured(cfg);
    if (tun_configured(cfg) || old_tun) && !env.is_root() {
        res.state = "root".to_string();
        res.detail = "TUN 模式重启需要 root：sudo proxyctl apply --restart\n  （或 App 菜单栏 →「重启内核」，走特权助手）".to_string();
        return res;
    }
    let conf = match write_config(paths, cfg) {
        Ok(p) => p,
        Err(e) => {
            res.detail = format!("写配置失败：{e}");
            return res;
        }
    };
    if old_tun {
        env.dns_override_off(paths, true);
    }
    let t0 = Instant::now();
    if let Err(e) = env.stop_core(paths, true, false, false) {
        res.downtime_ms = Some(t0.elapsed().as_millis() as i64);
        res.state = "error".to_string();
        res.detail = format!("无法停止旧内核（未改动任何状态）：{e}");
        return res;
    }
    if !env.wait_port_free(paths, cfg, 3.0) {
        res.downtime_ms = Some(t0.elapsed().as_millis() as i64);
        let detail = format!(
            "端口 {} 没有释放（旧内核可能卡死），未启动新内核",
            eff_port(paths, cfg)
        );
        return restart_rollback(
            paths,
            cfg,
            res,
            &olds,
            old_text,
            old_tun,
            opts.sysproxy_mode.as_deref(),
            &detail,
            env,
        );
    }
    let (mut started, mut detail) = env.start_core_try(paths, cfg, &conf, opts.quiet);
    if started {
        env.record_applied(paths, cfg, Some(&conf));
        if let Some(mismatch) = env.reload_effect_mismatch(paths, cfg) {
            started = false;
            detail = format!("启动后 /proxies 与配置不一致：{mismatch}");
            let _ = env.stop_core(paths, true, false, false);
            let _ = env.wait_port_free(paths, cfg, 3.0);
        } else {
            let post = env.post_start(
                paths,
                cfg,
                &PostStartOptions {
                    sysproxy: sp_mode(opts.sysproxy_mode.as_deref(), same_net),
                    do_test: opts.do_test,
                    tun_strict: false,
                    announce: !opts.quiet,
                    port: None,
                    api_port: None,
                },
            );
            if post.error.as_deref() == Some("tun") {
                env.dns_override_off(paths, true);
                started = false;
                detail = format!("TUN 接口未建立（{} 不可用）", crate::config::tun_iface());
            }
        }
    }
    res.downtime_ms = Some(t0.elapsed().as_millis() as i64);
    if started {
        res.ok = true;
        res.state = "restarted".to_string();
        res.detail = String::new();
        return res;
    }
    restart_rollback(
        paths,
        cfg,
        res,
        &olds,
        old_text,
        old_tun,
        opts.sysproxy_mode.as_deref(),
        &detail,
        env,
    )
}

pub fn prepared_restart(
    paths: &Paths,
    cfg: &Value,
    opts: &RestartOptions,
    env: &dyn ApplyEnv,
) -> RestartResult {
    env.prepared_restart(paths, cfg, opts)
}

// ------------------------------------------------------------------ apply core

fn dry_detail(plan: &DiffPlan) -> String {
    if plan.baseline {
        return "缺少应用快照：apply 会先自动推断，推断不出来才需要 apply --restart 重启一次建立基线".to_string();
    }
    let mut parts = Vec::new();
    if !plan.hot.is_empty() {
        parts.push(format!("可热生效：{}", plan.hot.join("、")));
    }
    if !plan.cold.is_empty() {
        let labels: Vec<&str> = plan.cold.iter().map(|c| c.label.as_str()).collect();
        parts.push(format!("需重启：{}", labels.join("、")));
    }
    if parts.is_empty() {
        "配置已是最新".to_string()
    } else {
        parts.join("；")
    }
}

pub fn apply_core(
    paths: &Paths,
    cfg: &Value,
    result: &mut ApplyResult,
    opts: ApplyOptions,
    env: &dyn ApplyEnv,
) -> i32 {
    let pid = env.running_pid(paths);
    result.pid = pid;
    if pid.is_none() {
        let (okc, why) = env.check_rendered(paths, cfg);
        if !okc {
            result.ok = false;
            result.state = "error".to_string();
            result.code = 1;
            result.written = false;
            result.detail = format!(
                "配置校验失败（内核没动）：\n{}",
                why.trim().chars().take(800).collect::<String>()
            );
            return 1;
        }
        if opts.dry {
            result.written = false;
            result.state = "dry_run".to_string();
            result.code = 0;
            result.detail = "内核没在跑（dry-run：未写入任何文件）".to_string();
            return 0;
        }
        if let Err(e) = write_config(paths, cfg) {
            result.ok = false;
            result.state = "error".to_string();
            result.code = 1;
            result.written = false;
            result.detail = format!("写配置失败：{e}");
            return 1;
        }
        result.written = true;
        result.state = "not_running".to_string();
        result.code = 0;
        result.detail = "内核没在跑，配置已校验并写好（proxyctl up 后生效）".to_string();
        return 0;
    }
    let _lock = match ApplyLock::acquire(paths, 10.0) {
        Ok(l) => l,
        Err(e) => {
            result.ok = false;
            result.state = "error".to_string();
            result.code = 1;
            result.written = false;
            result.detail = e;
            return 1;
        }
    };
    let code = apply_plan(paths, cfg, result, opts, env);
    result.code = code;
    code
}

fn apply_plan(
    paths: &Paths,
    cfg: &Value,
    result: &mut ApplyResult,
    opts: ApplyOptions,
    env: &dyn ApplyEnv,
) -> i32 {
    let mut plan = diff_plan(paths, cfg, env);
    if plan.baseline {
        if baseline_from_running(paths, cfg, !opts.dry, env).is_some() {
            plan = diff_plan(paths, cfg, env);
        }
    }
    result.cold = plan.cold.clone();
    result.cold_keys = plan.cold.iter().map(|c| c.key.clone()).collect();
    result.needs_restart = !plan.cold.is_empty();
    if plan.baseline {
        result.cold = vec![ColdChange {
            key: "baseline".to_string(),
            label: "缺少应用快照，需要重启一次建立基线".to_string(),
        }];
        result.cold_keys = vec!["baseline".to_string()];
        result.needs_restart = true;
    } else {
        result.hot = !plan.hot.is_empty();
    }
    if opts.dry {
        result.detail = dry_detail(&plan);
        let code = if result.needs_restart { 3 } else { 0 };
        result.state = "dry_run".to_string();
        result.code = code;
        return code;
    }
    ensure_rule_files(paths, cfg);
    let (okc, why) = env.check_rendered(paths, cfg);
    if !okc {
        result.ok = false;
        result.state = "error".to_string();
        result.code = 1;
        result.written = false;
        result.detail = format!(
            "配置校验失败（内核没动）：\n{}",
            why.trim().chars().take(800).collect::<String>()
        );
        return 1;
    }
    let pre_olds = snapshot_rule_files(paths, cfg);
    if plan.baseline {
        if !opts.want_restart {
            if let Err(e) = write_config(paths, cfg) {
                result.ok = false;
                result.state = "error".to_string();
                result.code = 1;
                result.detail = format!("写配置失败：{e}");
                return 1;
            }
            result.written = true;
            result.state = "needs_restart".to_string();
            result.code = 3;
            result.detail = "缺少应用快照（升级后第一次）：apply 会先自动推断，推断不出来才需要重启一次建立基线".to_string();
            return 3;
        }
    } else if !plan.hot.is_empty() {
        let (okh, done, why) = hot_apply(paths, cfg, &plan, env);
        if !okh {
            if !done.is_empty() {
                let tags: Vec<String> = done
                    .iter()
                    .filter(|t| *t != "active")
                    .cloned()
                    .collect();
                patch_applied(paths, cfg, &tags, None);
            }
            result.ok = false;
            result.state = "error".to_string();
            result.code = 1;
            result.written = false;
            result.applied = done;
            result.detail = why;
            return 1;
        }
        result.applied = done.clone();
        let tags: Vec<String> = done
            .iter()
            .filter(|t| *t != "active")
            .cloned()
            .collect();
        let active = if done.iter().any(|t| t == "active") {
            Some(plan.wanted_active.as_str())
        } else {
            None
        };
        patch_applied(paths, cfg, &tags, active);
    }
    if result.needs_restart {
        if !opts.want_restart {
            if let Err(e) = write_config(paths, cfg) {
                result.ok = false;
                result.state = "error".to_string();
                result.code = 1;
                result.detail = format!("写配置失败：{e}");
                return 1;
            }
            result.written = true;
            result.state = "needs_restart".to_string();
            result.code = 3;
            result.detail = "以下改动必须重启内核才生效".to_string();
            return 3;
        }
        let ropts = RestartOptions {
            quiet: opts.quiet,
            do_test: opts.do_test,
            pre_olds: Some(pre_olds),
            sysproxy_mode: None,
        };
        let res = env.prepared_restart(paths, cfg, &ropts);
        result.restarted = res.ok;
        result.downtime_ms = res.downtime_ms;
        if res.ok {
            result.cold.clear();
            result.cold_keys.clear();
            result.needs_restart = false;
            result.restarted = true;
            result.written = true;
            result.active = env.live_active(paths, cfg);
            result.state = "ok".to_string();
            result.code = 0;
            return 0;
        }
        let rc = match res.state.as_str() {
            "rolled_back" => 4,
            "failed" => 5,
            _ => 1,
        };
        if res.state == "rolled_back" || res.state == "failed" {
            result.applied.clear();
        }
        result.ok = false;
        result.state = if res.state.is_empty() {
            "error".to_string()
        } else {
            res.state
        };
        result.code = rc;
        result.written = false;
        result.detail = res.detail;
        return rc;
    }
    if let Err(e) = write_config(paths, cfg) {
        result.ok = false;
        result.state = "error".to_string();
        result.code = 1;
        result.written = false;
        result.detail = format!("写配置失败：{e}");
        return 1;
    }
    result.active = env.live_active(paths, cfg);
    result.written = true;
    result.state = "ok".to_string();
    result.code = 0;
    if result.applied.is_empty() {
        result.detail = "配置已是最新".to_string();
    }
    0
}

// ------------------------------------------------------------------ real environment helpers

fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn real_running_pid(paths: &Paths) -> Option<i64> {
    let pid_path = paths.pid_file();
    let text = fs::read_to_string(&pid_path).ok()?;
    let pid: i64 = text.trim().parse().ok()?;
    if !pid_alive(pid) {
        return None;
    }
    let (rc, o) = run_cmd(
        &[
            "ps".to_string(),
            "-o".to_string(),
            "comm=".to_string(),
            "-p".to_string(),
            pid.to_string(),
        ],
        5,
    );
    if rc == 0 && !o.contains("sing-box") {
        let _ = fs::remove_file(&pid_path);
        return None;
    }
    Some(pid)
}

pub fn real_pid_start_epoch(pid: i64) -> Option<f64> {
    let (rc, o) = run_cmd(
        &[
            "ps".to_string(),
            "-o".to_string(),
            "lstart=".to_string(),
            "-p".to_string(),
            pid.to_string(),
        ],
        5,
    );
    if rc != 0 || o.trim().is_empty() {
        return None;
    }
    let joined: String = o.split_whitespace().take(5).collect::<Vec<_>>().join(" ");
    let naive = chrono::NaiveDateTime::parse_from_str(&joined, "%a %b %d %H:%M:%S %Y").ok()?;
    use chrono::TimeZone;
    Local
        .from_local_datetime(&naive)
        .single()
        .map(|dt| dt.timestamp() as f64)
}

pub fn real_start_core_try(
    paths: &Paths,
    cfg: &Value,
    config_path: &Path,
    quiet: bool,
) -> (bool, String) {
    let core = core_path(paths, cfg);
    if !core.exists() {
        return (false, format!("内核不存在：{}", core.display()));
    }
    let log_path = paths.singbox_log();
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let log = match OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
    {
        Ok(f) => f,
        Err(e) => return (false, format!("打开日志失败：{e}")),
    };
    let log2 = match log.try_clone() {
        Ok(f) => f,
        Err(e) => return (false, format!("复制日志句柄失败：{e}")),
    };
    let child = std::process::Command::new(&core)
        .arg("run")
        .arg("-c")
        .arg(config_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(log2))
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return (false, format!("启动内核失败：{e}")),
    };
    let pid = child.id() as i64;
    std::thread::sleep(Duration::from_millis(350));
    match child.try_wait() {
        Ok(Some(st)) => (false, format!("内核立即退出（{st}）")),
        Ok(None) => {
            let _ = secure_write(&paths.pid_file(), format!("{pid}\n").as_bytes());
            if !quiet {
                eprintln!("内核已启动（pid {pid}）");
            }
            (true, format!("pid {pid}"))
        }
        Err(e) => (false, format!("等待内核启动失败：{e}")),
    }
}

pub fn real_stop_core(
    paths: &Paths,
    _quiet: bool,
    clear_active: bool,
    _strict: bool,
) -> Result<(), String> {
    let pid_path = paths.pid_file();
    let pid = fs::read_to_string(&pid_path)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok());
    if let Some(pid) = pid {
        if pid_alive(pid) {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
            let end = Instant::now() + Duration::from_secs(4);
            while Instant::now() < end && pid_alive(pid) {
                std::thread::sleep(Duration::from_millis(100));
            }
            if pid_alive(pid) {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if pid_alive(pid) {
                return Err("无法停止内核（权限不足或卡在不可中断状态）".to_string());
            }
        }
    }
    if clear_active {
        let _ = fs::remove_file(&pid_path);
    }
    Ok(())
}

pub fn real_wait_port_free(paths: &Paths, cfg: &Value, timeout_secs: f64) -> bool {
    let port = eff_port(paths, cfg);
    let end = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.0));
    loop {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let open = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok();
        if !open {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[allow(dead_code)]
fn _unused(_: &str) -> String {
    let _ = load_cfg;
    let _ = api_secret;
    String::new()
}
