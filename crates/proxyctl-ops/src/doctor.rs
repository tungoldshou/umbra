//! 体检 / 初始化 / v2rayN 导入 / 唤醒自愈。
//!
//! 对应 Python 版 `proxyctl` 的 `cmd_setup` / `cmd_import` / `cmd_doctor`（含 `_doctor_fix`）/
//! `cmd_wake`：
//! * `doctor`：内核存在/隔离属性、DNS 加密、配置校验、规则集、热能力、应用状态、端口、
//!   系统代理、TUN/DNS 接管、文件权限、Clash API 鉴权、日志报错、可选升级检查与快照校验；
//!   `--json` 只输出一份 JSON（`DoctorReport`），`--fix` 执行可修复项并把结果放进 `fixed`；
//! * `wake`：压日志 + 可选「延迟不通才预检重启」，状态写入 `runtime/wake.json`（0600）；
//!   `--json` 输出对齐 `WakeOutcome`（`slept/reloaded/trimmed/skipped` 等字段）；
//! * `import`：调用系统 `/usr/bin/sqlite3 -json` 只读读取 v2rayN `guiNDB.db`（零 C 依赖）；
//! * `setup`：复制内核与 `.srs` 规则集到根部目录并校验配置。
//!
//! 所有外部副作用（命令执行、系统代理、TUN/DNS、Clash API、重启等）都经 [`DoctorEnv`] 抽象，
//! 测试注入 [`FakeEnv`] 并用 `TempDir` 隔离，不碰真实网络、真实内核或根目录 `nodes.json`/`runtime/`。

use crate::rules::RulesArgs;
use crate::update;
use crate::util::{die, err_msg, info, json_line, json_pretty, ok, out, value_i64, value_truthy, warn};
use proxyctl_core::apply;
use proxyctl_core::config;
use proxyctl_core::io_utils;
use proxyctl_core::log_parse;
use proxyctl_core::render;
use proxyctl_core::Paths;
use proxyctl_sys::platform::SystemRunner;
use proxyctl_sys::proc;
use proxyctl_sys::sysproxy::{self, ServiceProxyState};
use proxyctl_sys::tun_dns;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HY2_TYPE: &str = "hysteria2";
const PASSWORD_KEY: &str = "password";
const WAKE_RELOAD_MIN_GAP: f64 = 20.0;
const SQLITE3: &str = "/usr/bin/sqlite3";
const DOCTOR_LOG_LIMIT: usize = 4000;
const DOH_STATUS_URL: &str = "https://doh.pub/dns-query";

// --------------------------------------------------------------------------- 参数结构

#[derive(Debug, Clone, Default)]
pub struct ImportArgs {
    pub db: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DoctorArgs {
    pub fix: bool,
    pub check_update: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Default)]
pub struct WakeArgs {
    pub gap: f64,
    pub no_reload: bool,
    pub no_trim: bool,
    pub restart_if_unhealthy: bool,
    pub quiet: bool,
    pub json: bool,
}

// --------------------------------------------------------------------------- 外部环境抽象

/// Clash API 鉴权探测结果（不带 secret 访问 `/version`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiProbe {
    /// 无需鉴权即可访问（2xx）—— 裸奔。
    Open,
    /// 401/403 —— 需要鉴权。
    NeedsAuth,
    /// 其他 HTTP 状态码。
    Status(u16),
    /// 连接失败 / 超时。
    Unreachable,
}

/// doctor / fix / wake / import 用到的全部外部副作用。默认实现走真实系统，测试注入 Fake。
pub trait DoctorEnv {
    fn running_pid(&self, paths: &Paths) -> Option<u32> {
        proc::running_pid(paths, &SystemRunner)
    }

    fn run_cmd(&self, argv: &[String], timeout_secs: u64) -> (i32, String) {
        io_utils::run_cmd(argv, timeout_secs)
    }

    fn core_quarantined(&self, core: &Path) -> bool {
        proc::core_quarantined(core, &SystemRunner)
    }

    fn core_notarized(&self, core: &Path) -> bool {
        proc::core_notarized(core, &SystemRunner)
    }

    fn core_version_tuple(&self, paths: &Paths, cfg: &Value) -> Option<(u32, u32, u32)> {
        config::core_version_tuple(paths, cfg)
    }

    fn check_config(&self, paths: &Paths, cfg: &Value) -> (bool, String) {
        apply::check_config(paths, cfg)
    }

    fn applied_status(&self, paths: &Paths, cfg: &Value) -> apply::AppliedStatus {
        apply::applied_status(paths, cfg, &apply::RealEnv)
    }

    fn is_root(&self) -> bool {
        proxyctl_sys::platform::have_root()
    }

    fn listener_pids(&self, port: u16) -> Vec<u32> {
        proc::listener_pids(port, &SystemRunner)
    }

    fn port_open(&self, port: u16) -> bool {
        proc::port_open(port, "127.0.0.1", Duration::from_secs(1))
    }

    fn sysproxy_state(&self) -> BTreeMap<String, ServiceProxyState> {
        sysproxy::sysproxy_state(&SystemRunner)
    }

    fn utun_ready(&self, paths: &Paths) -> bool {
        tun_dns::utun_ready(paths, &SystemRunner, None)
    }

    fn dns_misconfigured(&self, cfg: &Value) -> Vec<String> {
        tun_dns::dns_misconfigured(cfg, &SystemRunner)
    }

    fn dns_override_on(&self, paths: &Paths, cfg: &Value) -> Result<(), String> {
        tun_dns::dns_override_on(cfg, paths, &SystemRunner)
    }

    fn sysproxy_off(&self, paths: &Paths) {
        let _ = sysproxy::sysproxy_off(paths, &SystemRunner, true);
    }

    fn api_probe(&self, api_port: u16) -> ApiProbe {
        api_probe_real(api_port)
    }

    fn doh_query_a(&self, domain: &str) -> Result<(Vec<String>, Option<i64>), String> {
        doh_query_a_real(domain)
    }

    fn update_status(&self, paths: &Paths) -> (String, bool, String) {
        update::cmd_update_status(paths, Option::<&update::UpdateArgs>::None)
    }

    /// 只读查询 sqlite3 并返回 JSON 文本（`/usr/bin/sqlite3 -json -readonly`）。
    fn sqlite_query_json(&self, db: &Path, sql: &str) -> Result<String, String> {
        let argv = vec![
            SQLITE3.to_string(),
            "-json".to_string(),
            "-readonly".to_string(),
            db.to_string_lossy().into_owned(),
            sql.to_string(),
        ];
        let (rc, o) = io_utils::run_cmd(&argv, 30);
        if rc == 0 {
            Ok(o)
        } else {
            let msg = o.trim().to_string();
            Err(if msg.is_empty() { format!("sqlite3 退出码 {rc}") } else { msg })
        }
    }

    fn rules_update(&self, paths: &Paths) -> i32 {
        crate::rules::cmd_rules(
            paths,
            &RulesArgs {
                action: "update".to_string(),
                json: false,
            },
        )
    }

    fn apply_restart(&self, paths: &Paths, cfg: &Value) -> i32 {
        let mut result = apply::ApplyResult::new(paths, cfg, false);
        apply::apply_core(
            paths,
            cfg,
            &mut result,
            apply::ApplyOptions {
                dry: false,
                want_restart: true,
                do_test: false,
                quiet: true,
            },
            &apply::RealEnv,
        )
    }

    fn write_config(&self, paths: &Paths, cfg: &Value) -> Result<PathBuf, String> {
        render::write_config(paths, cfg).map_err(|e| e.to_string())
    }

    fn delay_test(&self, paths: &Paths, name: &str, api_port: u16) -> Option<i64> {
        proxyctl_core::clash::delay_test(paths, name, Some(api_port), 5)
    }

    /// 拿 apply 锁（5s 超时）后走预检重启；拿不到锁返回 `state="error"` 的失败结果。
    fn restart(&self, paths: &Paths, cfg: &Value) -> apply::RestartResult {
        match apply::ApplyLock::acquire(paths, 5.0) {
            Ok(_lock) => apply::prepared_restart(
                paths,
                cfg,
                &apply::RestartOptions {
                    quiet: true,
                    do_test: false,
                    pre_olds: None,
                    sysproxy_mode: None,
                },
                &apply::RealEnv,
            ),
            Err(e) => apply::RestartResult {
                ok: false,
                state: "error".to_string(),
                detail: e,
                downtime_ms: None,
            },
        }
    }

    fn sleep(&self, secs: u64) {
        std::thread::sleep(Duration::from_secs(secs));
    }
}

/// 真实系统环境。
pub struct RealDoctorEnv;

impl DoctorEnv for RealDoctorEnv {}

fn api_probe_real(api_port: u16) -> ApiProbe {
    let client = match reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(_) => return ApiProbe::Unreachable,
    };
    let url = format!("http://127.0.0.1:{api_port}/version");
    match client.get(&url).send() {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if resp.status().is_success() {
                ApiProbe::Open
            } else if code == 401 || code == 403 {
                ApiProbe::NeedsAuth
            } else {
                ApiProbe::Status(code)
            }
        }
        Err(_) => ApiProbe::Unreachable,
    }
}

fn doh_query_a_real(domain: &str) -> Result<(Vec<String>, Option<i64>), String> {
    let mut url = url::Url::parse(DOH_STATUS_URL).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("name", domain)
        .append_pair("type", "A");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(url)
        .header("accept", "application/dns-json")
        .send()
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().map_err(|e| e.to_string())?;
    let status = body.get("Status").and_then(Value::as_i64);
    let mut ans = Vec::new();
    if let Some(arr) = body.get("Answer").and_then(Value::as_array) {
        for a in arr {
            if a.get("type").and_then(Value::as_i64) == Some(1) {
                if let Some(d) = a.get("data").and_then(Value::as_str) {
                    ans.push(d.to_string());
                }
            }
        }
    }
    Ok((ans, status))
}

// --------------------------------------------------------------------------- 小工具

fn file_mode(path: &Path) -> Option<u32> {
    fs::metadata(path).ok().map(|m| m.mode() & 0o777)
}

fn url_scheme(url: &str) -> String {
    match url.split_once("://") {
        Some((s, _)) if !s.is_empty() => s.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn row_str(row: &Value, key: &str) -> String {
    match row.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => {
            if *b {
                "1".to_string()
            } else {
                "0".to_string()
            }
        }
        Some(other) => other.to_string(),
    }
}

fn row_int(row: &Value, key: &str) -> i64 {
    match row.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|u| u as i64))
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

// --------------------------------------------------------------------------- setup

/// `proxyctl setup`：创建默认配置、复制内核与 `.srs` 规则集、校验配置。
pub fn cmd_setup(paths: &Paths) -> i32 {
    let cfg = match config::load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    let _ = fs::create_dir_all(paths.runtime_dir());
    let core = config::core_path(paths, &cfg);
    if !core.exists() {
        let src = cfg
            .pointer("/core/source")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let src_path = PathBuf::from(src);
        if !src.is_empty() && src_path.exists() {
            if let Some(parent) = core.parent() {
                let _ = fs::create_dir_all(parent);
            }
            match fs::copy(&src_path, &core) {
                Ok(_) => {
                    let _ = fs::set_permissions(&core, fs::Permissions::from_mode(0o755));
                    ok(&format!("内核已复制：{}", core.display()));
                }
                Err(e) => {
                    warn(&format!("复制内核失败：{e}（请把 sing-box 放到 {}）", core.display()));
                }
            }
        } else {
            warn(&format!(
                "找不到内核来源 {}，请把 sing-box 放到 {} 或改 nodes.json 的 core.path",
                src_path.display(),
                core.display()
            ));
        }
    }
    let src_rs = config::v2rayn_home().join("bin").join("srss");
    let dst_dir = paths.assets_srss_dir();
    let _ = fs::create_dir_all(&dst_dir);
    let mut n = 0usize;
    if src_rs.exists() {
        if let Ok(rd) = fs::read_dir(&src_rs) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("srs") {
                    continue;
                }
                let dst = dst_dir.join(ent.file_name());
                if !dst.exists() && fs::copy(&p, &dst).is_ok() {
                    n += 1;
                }
            }
        }
    }
    ok(&format!("规则集已就绪（新复制 {n} 个）"));
    let has_nodes = cfg
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    if !has_nodes {
        info("还没有节点，接着跑：proxyctl import");
    } else {
        let (rc, o) = apply::check_config(paths, &cfg);
        if rc {
            ok("配置生成并校验通过");
        } else {
            err_msg(&format!("配置校验失败：\n{o}"));
        }
    }
    out("\n下一步：\n  proxyctl import          # 从 v2rayN 导入节点\n  proxyctl up              # 启动并开启系统代理\n  proxyctl doctor          # 体检");
    0
}

// --------------------------------------------------------------------------- import

const V2RAYN_TYPES: &[(i64, &str)] = &[
    (1, "vmess"),
    (2, "shadowsocks"),
    (3, "socks"),
    (4, "vless"),
    (5, "trojan"),
    (7, HY2_TYPE),
    (8, "tuic"),
    (11, "http"),
    (12, "socks"),
];

fn v2rayn_type(config_type: i64) -> Option<&'static str> {
    V2RAYN_TYPES
        .iter()
        .find(|(k, _)| *k == config_type)
        .map(|(_, v)| *v)
}

fn v2rayn_unsupported(config_type: i64) -> Option<&'static str> {
    match config_type {
        6 => Some("wireguard"),
        _ => None,
    }
}

fn node_bw(n: &Value, key: &str) -> String {
    match n.get(key) {
        Some(Value::Number(x)) => x.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "-".to_string(),
        Some(other) => other.to_string(),
    }
}

fn fmt_node(n: &Value, active: &str) -> String {
    let name = n.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let mark = if name == active {
        "▶"
    } else if value_truthy(n.get("disabled")) {
        "x"
    } else {
        " "
    };
    let t = n.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let bw = if t == HY2_TYPE {
        format!("  {}/{} Mbps", node_bw(n, "up_mbps"), node_bw(n, "down_mbps"))
    } else {
        String::new()
    };
    let mut extra: Vec<String> = Vec::new();
    if value_truthy(n.get("obfs")) {
        let obfs = match n.get("obfs") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        };
        extra.push(format!("obfs={obfs}"));
    }
    if value_truthy(n.get("public_key")) {
        extra.push("reality".to_string());
    }
    if let Some(tuned) = n.get("tuned").filter(|v| value_truthy(Some(v))) {
        let at = tuned.get("at").and_then(|v| v.as_str()).unwrap_or("");
        let day: String = at.chars().take(10).collect();
        extra.push(format!("tuned@{day}"));
    }
    let server = n.get("server").and_then(|v| v.as_str()).unwrap_or("");
    let port = match n.get("port") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    format!(" {mark} {name:<12} {t:<12} {server}:{port}{bw}  {}", extra.join(" "))
}

fn print_node_list(paths: &Paths, cfg: &Value) {
    let nodes = cfg
        .get("nodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if nodes.is_empty() {
        out("（没有节点，跑 proxyctl import 从 v2rayN 导入）");
        return;
    }
    let active = config::active_node(paths, cfg)
        .and_then(|n| n.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    out(&format!("节点（{} 个，▶ = 当前）：", nodes.len()));
    for n in &nodes {
        out(&fmt_node(n, &active));
    }
}

/// `proxyctl import`：从 v2rayN 的 `guiNDB.db` 导入节点到 `nodes.json`。
pub fn cmd_import(paths: &Paths, args: &ImportArgs) -> i32 {
    cmd_import_with(paths, args, &RealDoctorEnv)
}

pub fn cmd_import_with(paths: &Paths, args: &ImportArgs, env: &dyn DoctorEnv) -> i32 {
    let db = args
        .db
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| config::v2rayn_home().join("guiConfigs").join("guiNDB.db"));
    if !db.exists() {
        return die(&format!("找不到 v2rayN 数据库：{}", db.display()));
    }
    let mut cfg = match config::load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    let rows = match env.sqlite_query_json(&db, "SELECT * FROM ProfileItem") {
        Ok(text) => {
            let t = text.trim();
            if t.is_empty() {
                Vec::new()
            } else {
                match serde_json::from_str::<Value>(t) {
                    Ok(Value::Array(arr)) => arr,
                    Ok(_) => Vec::new(),
                    Err(e) => return die(&format!("解析 v2rayN 数据库失败：{e}")),
                }
            }
        }
        Err(e) => return die(&format!("读取 v2rayN 数据库失败：{e}")),
    };
    let mut added = 0usize;
    let mut skipped = 0usize;
    for row in &rows {
        let ct = row_int(row, "ConfigType");
        let t = match v2rayn_type(ct) {
            Some(t) => t,
            None => {
                let detail = match v2rayn_unsupported(ct) {
                    Some(why) => format!("（{why} 暂不支持，sing-box 侧还没实现）"),
                    None => String::new(),
                };
                let addr = row_str(row, "Address");
                warn(&format!("跳过不支持的类型 ConfigType={ct}{detail} ({addr})"));
                skipped += 1;
                continue;
            }
        };
        let addr = row_str(row, "Address");
        let remarks = row_str(row, "Remarks");
        let name = {
            let r = remarks.trim();
            if r.is_empty() {
                format!("{}-{}", addr.split('.').next().unwrap_or(""), t)
            } else {
                r.to_string()
            }
        };
        if config::node_by_name(&cfg, &name).is_some() {
            info(&format!("已存在，跳过：{name}"));
            skipped += 1;
            continue;
        }
        let port = row_int(row, "Port");
        let mut node = Map::new();
        node.insert("name".into(), json!(name));
        node.insert("type".into(), json!(t));
        node.insert("server".into(), json!(addr));
        node.insert("port".into(), json!(port));
        node.insert("remark".into(), json!(format!("imported from v2rayN ({addr})")));
        let id = row_str(row, "Id");
        if matches!(t, "vmess" | "vless" | "tuic") {
            node.insert("uuid".into(), json!(id));
        } else {
            node.insert(PASSWORD_KEY.to_string(), json!(id));
        }
        if value_truthy(row.get("StreamSecurity")) {
            node.insert("sni".into(), json!(row_str(row, "Sni")));
            node.insert("insecure".into(), json!(value_truthy(row.get("AllowInsecure"))));
        }
        let fp = row_str(row, "Fingerprint");
        if !fp.is_empty() {
            node.insert("fingerprint".into(), json!(fp));
        }
        let pk = row_str(row, "PublicKey");
        if !pk.is_empty() {
            node.insert("public_key".into(), json!(pk));
            node.insert("short_id".into(), json!(row_str(row, "ShortId")));
        }
        let flow = row_str(row, "Flow");
        if !flow.is_empty() {
            node.insert("flow".into(), json!(flow));
        }
        let network = row_str(row, "Network");
        let path = row_str(row, "Path");
        if network == "ws" || network == "grpc" {
            node.insert("transport".into(), json!(network));
            node.insert("path".into(), json!(path));
        } else if t == HY2_TYPE && !path.is_empty() {
            node.insert("obfs".into(), json!("salamander"));
            node.insert(format!("obfs_{PASSWORD_KEY}"), json!(path));
        }
        if t == HY2_TYPE {
            node.insert("up_mbps".into(), json!(50));
            node.insert("down_mbps".into(), json!(50));
        }
        if let Some(arr) = cfg.get_mut("nodes").and_then(|v| v.as_array_mut()) {
            arr.push(Value::Object(node));
        }
        ok(&format!("导入节点：{name} ({t} {addr}:{port})"));
        added += 1;
    }
    if !value_truthy(cfg.get("active")) {
        if let Some(first_name) = cfg
            .get("nodes")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|n| n.get("name"))
            .cloned()
        {
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert("active".into(), first_name);
            }
        }
    }
    if let Err(e) = config::save_cfg(paths, &cfg) {
        return die(&format!("保存 nodes.json 失败：{e}"));
    }
    out(&format!("\n导入 {added} 个，跳过 {skipped} 个。当前节点列表："));
    print_node_list(paths, &cfg);
    0
}

// --------------------------------------------------------------------------- doctor

struct Check {
    level: &'static str,
    label: &'static str,
    detail: String,
}

struct Fix {
    kind: &'static str,
    desc: String,
}

#[derive(Default)]
struct Diagnosis {
    checks: Vec<Check>,
    problems: usize,
    fixes: Vec<Fix>,
}

impl Diagnosis {
    fn rec(&mut self, level: &'static str, label: &'static str, detail: impl Into<String>) {
        self.checks.push(Check {
            level,
            label,
            detail: detail.into(),
        });
    }

    fn problem(&mut self, level: &'static str, label: &'static str, detail: impl Into<String>) {
        self.rec(level, label, detail);
        self.problems += 1;
    }

    fn fixable(&mut self, kind: &'static str, desc: impl Into<String>) {
        self.fixes.push(Fix {
            kind,
            desc: desc.into(),
        });
    }
}

fn print_check(c: &Check) {
    match c.level {
        "ok" => ok(&c.detail),
        "warn" => warn(&c.detail),
        "err" => err_msg(&c.detail),
        _ => info(&c.detail),
    }
}

fn report_json(d: &Diagnosis, fixed: &[String]) -> Value {
    json!({
        "ok": d.problems == 0,
        "problems": d.problems,
        "fixable": d.fixes
            .iter()
            .map(|f| json!({"kind": f.kind, "desc": f.desc}))
            .collect::<Vec<_>>(),
        "fixed": fixed,
        "checks": d.checks
            .iter()
            .map(|c| json!({"level": c.level, "message": c.detail, "label": c.label, "detail": c.detail}))
            .collect::<Vec<_>>(),
    })
}

fn diagnose(paths: &Paths, cfg: &Value, args: &DoctorArgs, env: &dyn DoctorEnv) -> Diagnosis {
    let mut d = Diagnosis::default();
    // 先记下权限：下面 check_config() 会重写 config.json（顺带 chmod 600），
    // 等检查走到权限那一项时早就被改回来了，检查会永远「通过」。
    let cfgp = paths.config_json();
    let cfgp_mode = file_mode(&cfgp);
    let log_path = paths.singbox_log();
    let log_mode = file_mode(&log_path);

    let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));

    // 1. 内核存在 / 版本 / 隔离属性
    let core = config::core_path(paths, cfg);
    if core.exists() {
        let argv = vec![core.to_string_lossy().into_owned(), "version".to_string()];
        let (_, o) = env.run_cmd(&argv, 10);
        let first = o.lines().next().unwrap_or("").trim();
        let detail = if !first.is_empty() {
            format!("内核 {first}")
        } else {
            format!("内核 {}", core.display())
        };
        d.rec("ok", "内核", detail);
        if env.core_quarantined(&core) {
            let name = core
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            d.problem(
                "err",
                "内核",
                format!(
                    "内核带 com.apple.quarantine 隔离属性 —— Finder 双击或 open 会被 Gatekeeper 拦下并弹「未打开\"{name}\"」"
                ),
            );
            d.fixable("quarantine", "去掉内核的 quarantine 隔离属性");
        } else if !env.core_notarized(&core) {
            d.rec(
                "info",
                "内核",
                "内核未公证（Gatekeeper 拒绝 spctl --add）——别在 Finder 里双击它，proxyctl 从终端启动不受影响",
            );
        }
    } else {
        d.problem("err", "内核", format!("内核缺失 {}", core.display()));
    }

    // 2. DNS 加密
    for (label, key) in [
        ("bootstrap", "bootstrap_dns"),
        ("direct", "direct_dns"),
        ("remote", "remote_dns"),
    ] {
        let url = c.get(key).and_then(|v| v.as_str()).unwrap_or("");
        let scheme = url_scheme(url);
        if matches!(scheme.as_str(), "https" | "h3" | "tls" | "quic") {
            d.rec("ok", "DNS 加密", format!("{label} DNS 已加密：{url}"));
        } else {
            d.problem(
                "err",
                "DNS 加密",
                format!("{label} DNS 是明文（{url}）—— 明文公共 DNS 会被污染，这是上次断网的原因"),
            );
        }
    }

    // 3. 配置校验
    let (cfg_ok, cfg_out) = env.check_config(paths, cfg);
    if cfg_ok {
        d.rec("ok", "配置校验", "生成的 sing-box 配置校验通过");
    } else {
        d.problem("err", "配置校验", format!("配置校验失败：\n{cfg_out}"));
    }

    // 4. 规则集
    let rs: Vec<String> = render::rule_set_defs(paths, cfg)
        .iter()
        .filter_map(|x| {
            x.get("tag")
                .and_then(|t| t.as_str())
                .map(|s| s.to_string())
        })
        .collect();
    let cn_direct = value_truthy(c.get("cn_direct"));
    if cn_direct && rs.len() < 3 {
        d.rec(
            "warn",
            "规则集",
            format!(
                "规则集不全（只有 [{}]），国内直连会退化；跑 proxyctl rules update",
                rs.join(", ")
            ),
        );
        d.fixable("rules", "更新缺失的规则集");
    } else {
        let list = if rs.is_empty() {
            "无".to_string()
        } else {
            rs.join(", ")
        };
        d.rec("ok", "规则集", format!("规则集：{list}"));
    }

    // 5. 内核热能力
    if let Some(v) = env.core_version_tuple(paths, cfg) {
        let min = render::CORE_RS_MIN;
        if v >= min {
            d.rec(
                "ok",
                "内核热能力",
                format!(
                    "热能力：本地规则集 fswatch 换载可用（内核 {}.{}.{}）；整体 PUT /configs 仍是空实现，骨架改动走预检重启",
                    v.0, v.1, v.2
                ),
            );
        } else {
            d.rec(
                "warn",
                "内核热能力",
                format!(
                    "内核 {}.{}.{} 太老（<{}.{}.{}）：名单改动不能热生效，会退回内联规则 + 重启",
                    v.0, v.1, v.2, min.0, min.1, min.2
                ),
            );
        }
    }

    // 6. 应用状态（只在内核在跑时检查）
    let pid = env.running_pid(paths);
    if pid.is_some() {
        let st = env.applied_status(paths, cfg);
        if st.baseline {
            d.rec(
                "info",
                "应用状态",
                "还没有应用快照：跑一次 apply 会先用运行证据自动建立基线；推断不出来才需要 apply --restart",
            );
            d.fixable("apply", "跑一次 apply 建立应用基线（能自动推断就不重启）");
        }
        if !st.cold.is_empty() {
            let labels: Vec<&str> = st.cold.iter().map(|x| x.label.as_str()).collect();
            d.rec(
                "warn",
                "应用状态",
                format!("有改动还没生效：{}（proxyctl apply --restart）", labels.join("、")),
            );
            d.fixable("apply", "重启内核让待生效的改动生效");
        }
        if !st.drift.is_empty() {
            d.rec(
                "warn",
                "应用状态",
                format!(
                    "运行时规则集与内核已载入的不一致：{}（proxyctl apply 可热修，不用重启）",
                    st.drift.join("、")
                ),
            );
            d.fixable("apply", "热应用规则集改动");
        }
        if !st.baseline && st.cold.is_empty() && st.drift.is_empty() {
            let at = st.at.clone().unwrap_or_else(|| "None".to_string());
            d.rec("ok", "应用状态", format!("配置已同步（{at}）"));
        }
    }

    // 7. 广告拦截
    if config::truthy_default(c.get("ad_block"), true) {
        if rs.iter().any(|t| t == "geosite-category-ads-all") {
            d.rec(
                "ok",
                "广告拦截",
                "广告拦截：已开启（geosite-category-ads-all 规则集就绪）",
            );
        } else {
            d.rec(
                "warn",
                "广告拦截",
                "广告拦截已开启但缺少 geosite-category-ads-all.srs；跑 proxyctl rules update",
            );
            d.fixable("rules", "更新广告规则集");
        }
    }

    // 8. 端口 / 进程
    let port = config::eff_port(paths, cfg);
    let api = config::eff_api_port(paths, cfg);
    let pl = env.listener_pids(port);
    let self_listening = match pid {
        Some(p) => pl.contains(&p) || (pl.is_empty() && env.port_open(port)),
        None => false,
    };
    if self_listening {
        d.rec(
            "ok",
            "端口",
            format!("端口 {port} 由本工具的实例监听（pid {}）", pid.unwrap_or(0)),
        );
    } else if !pl.is_empty() {
        let argv = vec![
            "ps".to_string(),
            "-o".to_string(),
            "comm=".to_string(),
            "-p".to_string(),
            pl[0].to_string(),
        ];
        let (_, o2) = env.run_cmd(&argv, 5);
        d.problem(
            "err",
            "端口",
            format!("端口 {port} 被其他进程占用：pid {pl:?} {}", o2.trim()),
        );
    } else if env.port_open(port) {
        d.problem(
            "err",
            "端口",
            format!("端口 {port} 有进程在监听，但不属于本工具（看不到 pid，可能是 root 进程）"),
        );
    } else {
        d.rec("info", "端口", format!("端口 {port} 空闲"));
    }
    if !pl.is_empty() && pid != Some(pl[0]) {
        let argv = vec!["pgrep".to_string(), "-fl".to_string(), "v2rayN".to_string()];
        let (_, o3) = env.run_cmd(&argv, 5);
        let o3 = o3.trim();
        if !o3.is_empty() {
            let indented = o3.replace('\n', "\n    ");
            d.problem(
                "warn",
                "v2rayN",
                format!("检测到 v2rayN 正在运行，和本工具会抢端口/系统代理：\n    {indented}"),
            );
        }
    }

    // 9. 系统代理
    let st = env.sysproxy_state();
    let on: Vec<&String> = st.iter().filter(|(_, v)| v.enabled).map(|(s, _)| s).collect();
    if !on.is_empty() {
        let tgt = &st[on[0]];
        let listen = c.get("listen").and_then(|v| v.as_str()).unwrap_or("");
        let names: Vec<&str> = on.iter().map(|s| s.as_str()).collect();
        if tgt.port == port.to_string() && tgt.server == listen {
            d.rec(
                "ok",
                "系统代理",
                format!(
                    "系统代理指向本工具：{} → {}:{}",
                    names.join(", "),
                    tgt.server,
                    tgt.port
                ),
            );
        } else {
            d.rec(
                "warn",
                "系统代理",
                format!(
                    "系统代理指向别处：{} → {}:{}（期望 {listen}:{port}）",
                    names.join(", "),
                    tgt.server,
                    tgt.port
                ),
            );
        }
    } else {
        d.rec("info", "系统代理", "系统代理未开启");
    }

    // 10. TUN 接管与系统 DNS
    if tun_dns::tun_configured(cfg) {
        let iface = tun_dns::tun_iface();
        if env.utun_ready(paths) {
            d.rec("ok", "TUN", format!("TUN 已接管（{iface} 有 v4 地址）"));
        } else if pid.is_some() {
            d.problem(
                "err",
                "TUN",
                format!("配置要求 TUN 但 {iface} 没起来 —— 流量可能绕过内核泄漏"),
            );
        } else {
            d.rec("info", "TUN", "TUN 已配置但内核未运行");
        }
        if pid.is_some() {
            let bad = env.dns_misconfigured(cfg);
            if !bad.is_empty() {
                let list = bad.join(", ");
                d.problem(
                    "err",
                    "系统 DNS",
                    format!("系统 DNS 没指向 TUN（{list}）—— 查询会走路由器/运营商，泄漏"),
                );
                d.fixable("dns", format!("把 {list} 的 DNS 指回 TUN"));
            } else {
                d.rec(
                    "ok",
                    "系统 DNS",
                    format!("系统 DNS 全部指向 TUN（{}）", tun_dns::tun_dns_addr(cfg)),
                );
            }
        }
    }

    // 11. 文件权限
    if let Some(mode) = cfgp_mode {
        let name = cfgp
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "config.json".to_string());
        if mode & 0o077 != 0 {
            d.problem(
                "err",
                "文件权限",
                format!("{name} 权限是 {mode:03o}（含全部节点密码明文，应为 600）—— 跑 proxyctl gen 修复"),
            );
            d.fixable("chmod", format!("把 {name} 收紧到 600"));
        } else {
            d.rec("ok", "文件权限", format!("{name} 权限 {mode:03o}"));
        }
    }

    // 12. Clash API 鉴权
    if pid.is_some() && env.port_open(api) {
        match env.api_probe(api) {
            ApiProbe::Open => {
                d.problem(
                    "err",
                    "Clash API",
                    format!("clash api（{api}）无需鉴权即可访问 —— 本机任意进程/网页可读写代理状态"),
                );
                d.fixable("api", "给 clash api 加 secret（需要重启内核生效）");
            }
            ApiProbe::NeedsAuth => {
                d.rec("ok", "Clash API", format!("clash api 需要鉴权（{api}）"))
            }
            ApiProbe::Status(code) => {
                d.rec("warn", "Clash API", format!("clash api 返回 {code}（{api}）"))
            }
            ApiProbe::Unreachable => {
                d.rec("warn", "Clash API", format!("clash api 不可达（{api}）"))
            }
        }
    }

    // 13. 系统代理备份残留
    if paths.sysproxy_backup().exists() {
        let name = paths
            .sysproxy_backup()
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sysproxy_backup.json".to_string());
        d.rec(
            "warn",
            "系统代理备份",
            format!("存在系统代理备份 {name}：接管前的设置还没还原（proxyctl sysproxy off 会还原）"),
        );
        d.fixable("sysproxy", "把系统代理还原到接管前的状态");
    }

    // 14. 引导 DoH 解析节点域名
    let dom: Vec<String> = cfg
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|n| {
                    n.get("server")
                        .and_then(|s| s.as_str())
                        .map(|s| s.to_string())
                })
                .filter(|s| !config::is_ip(s))
                .collect()
        })
        .unwrap_or_default();
    if let Some(first) = dom.first() {
        match env.doh_query_a(first) {
            Ok((ans, _)) if !ans.is_empty() => {
                let shown: Vec<&str> = ans.iter().take(3).map(|s| s.as_str()).collect();
                d.rec(
                    "ok",
                    "引导 DoH",
                    format!("引导 DoH 可解析节点域名：{first} → {}", shown.join(", ")),
                );
            }
            Ok((_, status)) => {
                let stxt = status
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "None".to_string());
                d.problem(
                    "warn",
                    "引导 DoH",
                    format!("引导 DoH 未返回 {first} 的 A 记录（status={stxt}）"),
                );
            }
            Err(e) => d.problem("warn", "引导 DoH", format!("引导 DoH 查询失败：{e}")),
        }
    }

    // 15. 日志权限与报错
    if let Some(mode) = log_mode {
        let lname = log_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sing-box.log".to_string());
        if mode & 0o077 != 0 {
            d.problem(
                "err",
                "文件权限",
                format!("日志权限是 {mode:03o}（日志含访问过的域名，应为 600）"),
            );
            d.fixable("chmod", format!("把 {lname} 收紧到 600"));
        }
        let groups = log_parse::log_errors(paths, DOCTOR_LOG_LIMIT, log_parse::DOCTOR_LOG_RECENT_MIN);
        let real: Vec<&log_parse::LogError> = groups.iter().filter(|g| !g.noise).collect();
        let noisy: Vec<&log_parse::LogError> = groups.iter().filter(|g| g.noise).collect();
        let noise_n: usize = noisy.iter().map(|g| g.count).sum();
        if !real.is_empty() {
            for g in &real {
                let known = log_parse::log_known(&g.signature);
                if !known.is_empty() {
                    d.rec("info", "日志", format!("  已知归因（{} 条）：{known}", g.count));
                }
            }
            let top = real[0];
            let total: usize = real.iter().map(|g| g.count).sum();
            let top_sig = truncate_chars(&top.signature, 160);
            d.problem(
                "err",
                "日志",
                format!(
                    "日志本次运行有 {total} 条真实报错（{} 类），最多的一类：\n    {}× {top_sig}\n    完整分类：proxyctl log --errors",
                    real.len(),
                    top.count
                ),
            );
        } else {
            d.rec("ok", "日志", "日志本次运行无真实报错");
        }
        if noise_n > 0 {
            let snapshot_sniff: Vec<&log_parse::LogError> = noisy
                .iter()
                .filter(|g| g.signature.to_lowercase().contains("unpack request"))
                .copied()
                .collect();
            let sniff_n: usize = snapshot_sniff.iter().map(|g| g.count).sum();
            let switch_n = noise_n - sniff_n;
            if switch_n > 0 {
                d.rec(
                    "info",
                    "日志",
                    format!("另有 {switch_n} 条网络切换噪音（network unreachable / 无默认路由 等，内核自愈，不计入待处理）"),
                );
            }
            for g in snapshot_sniff {
                let known = log_parse::log_known(&g.signature);
                let txt = if !known.is_empty() {
                    known.to_string()
                } else {
                    truncate_chars(&g.signature, 120)
                };
                d.rec(
                    "info",
                    "日志",
                    format!("另有 {} 条会话级 sniff 噪音：{txt}", g.count),
                );
            }
        }
    }

    // 16. 版本检查（只在明确要求时才联网）
    if args.check_update {
        let (latest, newer, why) = env.update_status(paths);
        if !why.is_empty() {
            d.rec("info", "版本检查", format!("版本检查跳过：{why}"));
        } else if newer {
            d.rec(
                "warn",
                "版本检查",
                format!(
                    "有新版本 {} → {latest}（跑 proxyctl update 升级，失败会自动回滚）",
                    proxyctl_core::VERSION
                ),
            );
        } else {
            d.rec(
                "ok",
                "版本检查",
                format!("已是最新版本 {}", proxyctl_core::VERSION),
            );
        }
    }

    // 17. 版本快照完整性
    let snaps = crate::backup::snapshot_list(paths);
    if !snaps.is_empty() {
        let broken: Vec<&PathBuf> = snaps
            .iter()
            .filter(|p| !crate::backup::snapshot_verify(p).0)
            .collect();
        if !broken.is_empty() {
            let names: Vec<String> = broken
                .iter()
                .take(3)
                .filter_map(|p| {
                    p.file_name()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_string())
                })
                .collect();
            d.rec(
                "warn",
                "快照",
                format!(
                    "有 {} 份版本快照损坏，回滚到它们会失败：{}",
                    broken.len(),
                    names.join(", ")
                ),
            );
        }
    }

    d
}

/// 执行 doctor 登记的可修项。每项独立处理，一个失败不影响其余。
/// `quiet=true` 供 `doctor --json --fix` 使用：不打印人类可读内容，返回真正修好的描述。
fn doctor_fix(
    paths: &Paths,
    cfg: &Value,
    fixes: &[Fix],
    env: &dyn DoctorEnv,
    quiet: bool,
) -> Vec<String> {
    let mut fixed: Vec<String> = Vec::new();
    if !quiet {
        out("\n--- 自动修复 ---");
    }
    let kinds: Vec<&str> = fixes.iter().map(|f| f.kind).collect();
    let mut need_restart = false;
    for f in fixes {
        let desc = &f.desc;
        match f.kind {
            "chmod" => {
                let mut changed = false;
                for path in [paths.config_json(), paths.singbox_log()] {
                    let Some(name) = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_string())
                    else {
                        continue;
                    };
                    if !desc.contains(&name) {
                        continue;
                    }
                    if let Some(mode) = file_mode(&path) {
                        if mode & 0o077 != 0 {
                            match fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
                                Ok(()) => {
                                    if !quiet {
                                        ok(&format!("已收紧 {name} → 600"));
                                    }
                                    changed = true;
                                }
                                Err(e) => {
                                    if !quiet {
                                        warn(&format!("修复失败（{desc}）：{e}"));
                                    }
                                }
                            }
                        }
                    }
                }
                if changed {
                    fixed.push(desc.clone());
                }
            }
            "sysproxy" => {
                env.sysproxy_off(paths);
                fixed.push(desc.clone());
            }
            "dns" => match env.dns_override_on(paths, cfg) {
                Ok(()) => {
                    let bad = env.dns_misconfigured(cfg);
                    if bad.is_empty() {
                        if !quiet {
                            ok("系统 DNS 已指回 TUN");
                        }
                        fixed.push(desc.clone());
                    } else if !quiet {
                        warn(&format!("仍有网卡没指到 TUN：{}", bad.join(", ")));
                    }
                }
                Err(e) => {
                    if !quiet {
                        warn(&format!("修复失败（{desc}）：{e}"));
                    }
                }
            },
            "quarantine" => {
                let target = config::core_path(paths, cfg);
                let argv = vec![
                    "xattr".to_string(),
                    "-d".to_string(),
                    "com.apple.quarantine".to_string(),
                    target.to_string_lossy().into_owned(),
                ];
                let (rc, o) = env.run_cmd(&argv, 10);
                if rc == 0 {
                    if !quiet {
                        let name = target
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        ok(&format!("已去掉 {name} 的 quarantine 属性"));
                    }
                    fixed.push(desc.clone());
                } else if !quiet {
                    let o = o.trim();
                    let why = if o.is_empty() { "xattr 返回非零" } else { o };
                    warn(&format!(
                        "去隔离失败：{why}（手工执行：xattr -d com.apple.quarantine \"{}\"）",
                        target.display()
                    ));
                }
            }
            "rules" => {
                env.rules_update(paths);
                fixed.push(desc.clone());
            }
            "apply" => {
                // TUN 下 apply --restart 必须 root（要先还原 DNS 再停内核）。
                if tun_dns::tun_configured(cfg) && !env.is_root() {
                    if !quiet {
                        warn("TUN 模式重启内核需要 root，未执行 apply。请手动运行：");
                        out("  sudo proxyctl apply --restart");
                    }
                    continue;
                }
                let code = env.apply_restart(paths, cfg);
                match code {
                    0 => fixed.push(desc.clone()),
                    3 => {
                        if !quiet {
                            info("热的部分已生效，仍有改动待重启：sudo proxyctl apply --restart");
                        }
                        fixed.push(desc.clone());
                    }
                    other => {
                        if !quiet {
                            warn(&format!("应用改动失败（退出码 {other}）"));
                        }
                    }
                }
            }
            "api" => match env.write_config(paths, cfg) {
                Ok(_) => {
                    if !quiet {
                        ok("配置已重新生成（含 clash api secret）");
                    }
                    fixed.push(desc.clone());
                    need_restart = true;
                }
                Err(e) => {
                    if !quiet {
                        warn(&format!("修复失败（{desc}）：{e}"));
                    }
                }
            },
            _ => {}
        }
    }
    if !quiet {
        if need_restart && env.running_pid(paths).is_some() {
            out("");
            warn("clash api secret 需要重启内核才生效：sudo proxyctl restart");
        } else if kinds.iter().any(|k| *k == "rules") {
            out("");
            info("规则集已更新；名单型改动可用 proxyctl apply 热生效，静态 geo 规则集需重启");
        }
    }
    fixed
}

/// 体检主体：生成诊断 → 按模式打印 / 执行修复 → 返回 `(退出码, DoctorReport JSON)`。
fn doctor_core(paths: &Paths, cfg: &Value, args: &DoctorArgs, env: &dyn DoctorEnv) -> (i32, Value) {
    let diag = diagnose(paths, cfg, args, env);
    if !args.json {
        out("=== proxyctl doctor ===");
        for c in &diag.checks {
            print_check(c);
        }
    }
    if args.json {
        let fixed: Vec<String> = if args.fix && !diag.fixes.is_empty() {
            doctor_fix(paths, cfg, &diag.fixes, env, true)
        } else {
            Vec::new()
        };
        let report = report_json(&diag, &fixed);
        out(&json_pretty(&report));
        return (diag.problems as i32, report);
    }
    out("");
    if diag.problems > 0 {
        warn(&format!("发现 {} 个待处理项", diag.problems));
        if !diag.fixes.is_empty() {
            out(&format!("  可自动修复 {} 项：", diag.fixes.len()));
            for f in &diag.fixes {
                out(&format!("    · {}", f.desc));
            }
            if args.fix {
                doctor_fix(paths, cfg, &diag.fixes, env, false);
            } else {
                out("  跑 proxyctl doctor --fix 自动处理");
            }
        }
    } else {
        ok("体检通过");
    }
    (diag.problems as i32, report_json(&diag, &[]))
}

/// `proxyctl doctor`。
pub fn cmd_doctor(paths: &Paths, args: &DoctorArgs) -> i32 {
    cmd_doctor_with(paths, args, &RealDoctorEnv)
}

pub fn cmd_doctor_with(paths: &Paths, args: &DoctorArgs, env: &dyn DoctorEnv) -> i32 {
    let cfg = match config::load_cfg(paths, false) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    let (code, _report) = doctor_core(paths, &cfg, args, env);
    code
}

// --------------------------------------------------------------------------- wake

fn wake_core(paths: &Paths, args: &WakeArgs, env: &dyn DoctorEnv) -> Value {
    let cfg = config::try_load_cfg(paths);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let gap = if args.gap.is_finite() {
        args.gap.max(0.0)
    } else {
        0.0
    };
    let slept = gap.round_ties_even() as i64;
    let trimmed: u64 = if args.no_trim {
        0
    } else {
        log_parse::trim_log(paths, None, cfg.as_ref(), true, false)
    };

    let mut state: Map<String, Value> = fs::read_to_string(paths.wake_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let pid = env.running_pid(paths);
    let mut reloaded = false;
    let mut why = String::new();
    let mut downtime: Option<i64> = None;
    // 上次「预检重启失败、内核停在停住状态」会记 needs_recovery；下次带
    // --restart-if-unhealthy 时直接尝试恢复启动，而不是永远只说「内核没在跑」。
    let recovering = value_truthy(state.get("needs_recovery")) && pid.is_none();
    let mut ok_flag = true;

    if pid.is_none()
        && !(recovering && args.restart_if_unhealthy && !args.no_reload && cfg.is_some())
    {
        why = "内核没在跑".to_string();
    } else if args.no_reload {
        why = "带 --no-reload".to_string();
    } else if cfg.is_none() {
        why = "读不到 nodes.json".to_string();
    } else if !args.restart_if_unhealthy {
        why = "默认不动内核：醒来自愈只压日志；确实连不上时用 --restart-if-unhealthy，或 proxyctl apply --restart".to_string();
    } else {
        let cfg_ref = cfg.as_ref().unwrap();
        let last = state
            .get("last_restart")
            .and_then(Value::as_f64)
            .or_else(|| state.get("last_reload").and_then(Value::as_f64))
            .unwrap_or(0.0);
        if !recovering && now - last < WAKE_RELOAD_MIN_GAP {
            why = format!("距上次唤醒重启不足 {}s", WAKE_RELOAD_MIN_GAP as i64);
        } else if recovering {
            let res = env.restart(paths, cfg_ref);
            if res.ok {
                reloaded = true;
                downtime = res.downtime_ms;
                state.remove("needs_recovery");
            } else {
                ok_flag = false;
                let detail = if !res.detail.trim().is_empty() {
                    res.detail.trim().to_string()
                } else {
                    res.state.trim().to_string()
                };
                why = format!("恢复启动没做成：{}", truncate_chars(&detail, 120));
                if res.state == "failed" {
                    state.insert("needs_recovery".into(), json!(true));
                } else {
                    state.remove("needs_recovery");
                }
            }
        } else {
            // 先探一次：延迟正常就别为一次闪断制造空窗。第一次不通再等 2s 复测。
            let mut delay: Option<i64> = None;
            let mut probe_err: Option<String> = None;
            let active_name = config::active_node(paths, cfg_ref)
                .and_then(|n| n.get("name"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            match active_name {
                None => probe_err = Some("探测失败：没有可用节点".to_string()),
                Some(name) => {
                    let api_port = config::eff_api_port(paths, cfg_ref);
                    for attempt in 0..2 {
                        if attempt > 0 {
                            env.sleep(2);
                        }
                        delay = env.delay_test(paths, &name, api_port);
                        if delay.is_some() {
                            break;
                        }
                    }
                }
            }
            if let Some(d) = delay {
                why = format!("延迟 {d} ms，内核健康，不动它");
            } else if let Some(e) = probe_err {
                why = e;
            } else {
                let res = env.restart(paths, cfg_ref);
                if res.ok {
                    reloaded = true;
                    downtime = res.downtime_ms;
                    state.remove("needs_recovery");
                } else {
                    ok_flag = false;
                    let detail = if !res.detail.trim().is_empty() {
                        res.detail.trim().to_string()
                    } else {
                        res.state.trim().to_string()
                    };
                    why = format!("重启没做成：{}", truncate_chars(&detail, 120));
                    if res.state == "failed" {
                        state.insert("needs_recovery".into(), json!(true));
                    } else {
                        state.remove("needs_recovery");
                    }
                }
            }
        }
    }

    if reloaded {
        state.insert("last_reload".into(), json!(now));
        state.insert("last_restart".into(), json!(now));
    }
    let count = value_i64(state.get("count")) + 1;
    let at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    state.insert("at".into(), json!(at));
    state.insert("slept".into(), json!(slept));
    state.insert("reloaded".into(), json!(reloaded));
    state.insert("trimmed".into(), json!(trimmed));
    state.insert("count".into(), json!(count));
    let state_text = json_line(&Value::Object(state));
    let wake_file = paths.wake_file();
    if io_utils::secure_write(&wake_file, format!("{state_text}\n").as_bytes()).is_ok() {
        io_utils::handback(&wake_file);
    }

    if reloaded {
        let downtime_txt = downtime
            .map(|d| d.to_string())
            .unwrap_or_else(|| "None".to_string());
        let mut marker = format!(
            "wake {}：睡了 {slept}s，延迟不通，已预检重启内核（停机 {downtime_txt} ms）",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        if trimmed > 0 {
            marker.push_str(&format!("，日志丢弃 {} KB", trimmed / 1024));
        }
        log_parse::append_log_marker(paths, &marker);
    }

    let core_now = env.running_pid(paths).is_some();
    json!({
        "ok": ok_flag,
        "core": core_now,
        "reloaded": reloaded,
        "trimmed": trimmed,
        "skipped": why,
        "slept": slept,
        "downtime_ms": downtime,
    })
}

/// `proxyctl wake`：睡眠唤醒后的自愈（压日志；可选健康检测失败才预检重启）。
pub fn cmd_wake(paths: &Paths, args: &WakeArgs) -> i32 {
    cmd_wake_with(paths, args, &RealDoctorEnv)
}

pub fn cmd_wake_with(paths: &Paths, args: &WakeArgs, env: &dyn DoctorEnv) -> i32 {
    let outcome = wake_core(paths, args, env);
    if args.json {
        out(&json_line(&outcome));
        return 0;
    }
    if args.quiet {
        return 0;
    }
    let reloaded = outcome
        .get("reloaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let trimmed = outcome
        .get("trimmed")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let slept = outcome.get("slept").and_then(Value::as_i64).unwrap_or(0);
    if reloaded {
        let downtime = outcome
            .get("downtime_ms")
            .and_then(Value::as_i64)
            .map(|d| d.to_string())
            .unwrap_or_else(|| "None".to_string());
        ok(&format!(
            "唤醒自愈完成：延迟不通，内核已重启（停机 {downtime} ms），睡了约 {slept}s"
        ));
    } else {
        let why = outcome.get("skipped").and_then(Value::as_str).unwrap_or("");
        warn(&format!(
            "唤醒自愈没有动内核：{}",
            if why.is_empty() { "未请求" } else { why }
        ));
    }
    if trimmed > 0 {
        info(&format!(
            "日志顺手压掉 {:.1} MB",
            trimmed as f64 / 1_000_000.0
        ));
    }
    0
}

// --------------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeEnv {
        pid: RefCell<Option<u32>>,
        listeners: Vec<u32>,
        port_open: bool,
        sysproxy: BTreeMap<String, ServiceProxyState>,
        utun: bool,
        dns_bad: RefCell<Vec<String>>,
        api: ApiProbe,
        doh: Result<(Vec<String>, Option<i64>), String>,
        check_config: (bool, String),
        quarantined: bool,
        notarized: bool,
        version: Option<(u32, u32, u32)>,
        applied: apply::AppliedStatus,
        update: (String, bool, String),
        version_output: String,
        ps_output: String,
        pgrep_output: String,
        xattr_rc: i32,
        rules_calls: RefCell<usize>,
        apply_codes: RefCell<Vec<i32>>,
        restart_calls: RefCell<usize>,
        restart_results: RefCell<Vec<apply::RestartResult>>,
        delays: RefCell<Vec<Option<i64>>>,
        delay_calls: RefCell<usize>,
        sleep_calls: RefCell<usize>,
        sysproxy_off_calls: RefCell<usize>,
        dns_override_calls: RefCell<usize>,
        dns_override_ok: bool,
        write_config_calls: RefCell<usize>,
        root: bool,
    }

    impl Default for FakeEnv {
        fn default() -> Self {
            Self {
                pid: RefCell::new(None),
                listeners: Vec::new(),
                port_open: false,
                sysproxy: BTreeMap::new(),
                utun: false,
                dns_bad: RefCell::new(Vec::new()),
                api: ApiProbe::Unreachable,
                doh: Ok((Vec::new(), None)),
                check_config: (true, String::new()),
                quarantined: false,
                notarized: true,
                version: Some((1, 12, 12)),
                applied: apply::AppliedStatus {
                    at: None,
                    pid: None,
                    core_version: String::new(),
                    cold: Vec::new(),
                    drift: Vec::new(),
                    baseline: false,
                },
                update: (String::new(), false, "发布源不可达".to_string()),
                version_output: "sing-box version 1.12.12\n".to_string(),
                ps_output: String::new(),
                pgrep_output: String::new(),
                xattr_rc: 0,
                rules_calls: RefCell::new(0),
                apply_codes: RefCell::new(vec![0]),
                restart_calls: RefCell::new(0),
                restart_results: RefCell::new(Vec::new()),
                delays: RefCell::new(Vec::new()),
                delay_calls: RefCell::new(0),
                sleep_calls: RefCell::new(0),
                sysproxy_off_calls: RefCell::new(0),
                dns_override_calls: RefCell::new(0),
                dns_override_ok: true,
                write_config_calls: RefCell::new(0),
                root: false,
            }
        }
    }

    impl DoctorEnv for FakeEnv {
        fn running_pid(&self, _paths: &Paths) -> Option<u32> {
            *self.pid.borrow()
        }

        fn run_cmd(&self, argv: &[String], _timeout_secs: u64) -> (i32, String) {
            let first = argv.first().map(|s| s.as_str()).unwrap_or("");
            match first {
                "ps" => (0, self.ps_output.clone()),
                "pgrep" => (0, self.pgrep_output.clone()),
                "xattr" => (
                    self.xattr_rc,
                    if self.xattr_rc == 0 {
                        String::new()
                    } else {
                        "No such xattr".to_string()
                    },
                ),
                _ => (0, self.version_output.clone()),
            }
        }

        fn core_quarantined(&self, _core: &Path) -> bool {
            self.quarantined
        }

        fn core_notarized(&self, _core: &Path) -> bool {
            self.notarized
        }

        fn core_version_tuple(&self, _paths: &Paths, _cfg: &Value) -> Option<(u32, u32, u32)> {
            self.version
        }

        fn check_config(&self, _paths: &Paths, _cfg: &Value) -> (bool, String) {
            self.check_config.clone()
        }

        fn applied_status(&self, _paths: &Paths, _cfg: &Value) -> apply::AppliedStatus {
            self.applied.clone()
        }

        fn is_root(&self) -> bool {
            self.root
        }

        fn listener_pids(&self, _port: u16) -> Vec<u32> {
            self.listeners.clone()
        }

        fn port_open(&self, _port: u16) -> bool {
            self.port_open
        }

        fn sysproxy_state(&self) -> BTreeMap<String, ServiceProxyState> {
            self.sysproxy.clone()
        }

        fn utun_ready(&self, _paths: &Paths) -> bool {
            self.utun
        }

        fn dns_misconfigured(&self, _cfg: &Value) -> Vec<String> {
            self.dns_bad.borrow().clone()
        }

        fn dns_override_on(&self, _paths: &Paths, _cfg: &Value) -> Result<(), String> {
            *self.dns_override_calls.borrow_mut() += 1;
            if self.dns_override_ok {
                self.dns_bad.borrow_mut().clear();
                Ok(())
            } else {
                Err("networksetup failed".to_string())
            }
        }

        fn sysproxy_off(&self, _paths: &Paths) {
            *self.sysproxy_off_calls.borrow_mut() += 1;
        }

        fn api_probe(&self, _api_port: u16) -> ApiProbe {
            self.api
        }

        fn doh_query_a(&self, _domain: &str) -> Result<(Vec<String>, Option<i64>), String> {
            self.doh.clone()
        }

        fn update_status(&self, _paths: &Paths) -> (String, bool, String) {
            self.update.clone()
        }

        fn rules_update(&self, _paths: &Paths) -> i32 {
            *self.rules_calls.borrow_mut() += 1;
            0
        }

        fn apply_restart(&self, _paths: &Paths, _cfg: &Value) -> i32 {
            let mut codes = self.apply_codes.borrow_mut();
            if codes.len() > 1 {
                codes.remove(0)
            } else {
                codes.first().copied().unwrap_or(0)
            }
        }

        fn write_config(&self, _paths: &Paths, _cfg: &Value) -> Result<PathBuf, String> {
            *self.write_config_calls.borrow_mut() += 1;
            Ok(PathBuf::new())
        }

        fn delay_test(&self, _paths: &Paths, _name: &str, _api_port: u16) -> Option<i64> {
            *self.delay_calls.borrow_mut() += 1;
            let mut d = self.delays.borrow_mut();
            if d.is_empty() {
                None
            } else {
                d.remove(0)
            }
        }

        fn restart(&self, _paths: &Paths, _cfg: &Value) -> apply::RestartResult {
            *self.restart_calls.borrow_mut() += 1;
            let mut r = self.restart_results.borrow_mut();
            if r.len() > 1 {
                r.remove(0)
            } else {
                r.first().cloned().unwrap_or(apply::RestartResult {
                    ok: false,
                    state: "failed".to_string(),
                    detail: "没有配置重启结果".to_string(),
                    downtime_ms: None,
                })
            }
        }

        fn sleep(&self, _secs: u64) {
            *self.sleep_calls.borrow_mut() += 1;
        }
    }

    fn setup_paths() -> (tempfile::TempDir, Paths) {
        let td = tempfile::tempdir().unwrap();
        let paths = Paths::new(td.path());
        fs::create_dir_all(paths.runtime_dir()).unwrap();
        (td, paths)
    }

    fn write_cfg_with_ip_node(paths: &Paths) -> Value {
        let mut cfg = config::load_cfg(paths, true).unwrap();
        cfg["nodes"] = json!([{
            "name": "n1",
            "type": "vless",
            "server": "203.0.113.1",
            "port": 443,
            "uuid": "11111111-1111-1111-1111-111111111111"
        }]);
        cfg["active"] = json!("n1");
        config::save_cfg(paths, &cfg).unwrap();
        cfg
    }

    fn fake_core(paths: &Paths) {
        fs::create_dir_all(paths.root.join("bin")).unwrap();
        // 非可执行占位文件：core.exists() 为真，不会真的执行任何内核。
        fs::write(paths.root.join("bin").join("sing-box"), b"").unwrap();
    }

    #[test]
    fn doctor_json_contract_and_fix() {
        let (_td, paths) = setup_paths();
        let cfg = write_cfg_with_ip_node(&paths);
        fake_core(&paths);
        // 0644 的 config.json → 权限 err + 可修复 chmod
        fs::write(paths.config_json(), b"{}").unwrap();
        fs::set_permissions(paths.config_json(), fs::Permissions::from_mode(0o644)).unwrap();

        let env = FakeEnv::default();
        let args = DoctorArgs {
            fix: false,
            check_update: false,
            json: true,
        };
        let (code, report) = doctor_core(&paths, &cfg, &args, &env);
        assert_eq!(code, 1);
        assert_eq!(report["ok"], false);
        assert_eq!(report["problems"], 1);
        let obj = report.as_object().unwrap();
        assert_eq!(obj.len(), 5, "DoctorReport 顶层必须恰好 5 个字段");
        for key in ["ok", "problems", "fixable", "fixed", "checks"] {
            assert!(report.get(key).is_some(), "缺少字段 {key}");
        }
        assert!(report["ok"].is_boolean());
        assert!(report["problems"].is_number());
        assert_eq!(report["fixed"].as_array().unwrap().len(), 0);

        let checks = report["checks"].as_array().unwrap();
        assert!(!checks.is_empty());
        for c in checks {
            let lvl = c["level"].as_str().unwrap();
            assert!(matches!(lvl, "ok" | "info" | "warn" | "err"), "非法 level：{lvl}");
            assert!(!c["message"].as_str().unwrap().is_empty());
            assert!(!c["label"].as_str().unwrap().is_empty());
            assert!(!c["detail"].as_str().unwrap().is_empty());
            assert_eq!(c.as_object().unwrap().len(), 4);
        }
        assert!(checks.iter().any(|c| {
            c["level"] == "err"
                && c["label"] == "文件权限"
                && c["detail"].as_str().unwrap().contains("权限是 644")
        }));
        assert!(checks.iter().any(|c| {
            c["level"] == "ok"
                && c["label"] == "内核"
                && c["detail"].as_str().unwrap().contains("sing-box version 1.12.12")
        }));

        let fixable = report["fixable"].as_array().unwrap();
        let kinds: Vec<&str> = fixable
            .iter()
            .map(|f| f["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"chmod"), "缺 chmod 可修项：{kinds:?}");
        assert!(kinds.contains(&"rules"), "缺广告规则集可修项：{kinds:?}");
        for f in fixable {
            assert_eq!(f.as_object().unwrap().len(), 2);
            assert!(!f["kind"].as_str().unwrap().is_empty());
            assert!(!f["desc"].as_str().unwrap().is_empty());
        }
        assert_eq!(*env.rules_calls.borrow(), 0, "不带 --fix 不得执行修复");

        // --fix：执行修复并在 fixed 中如实汇报
        fs::set_permissions(paths.config_json(), fs::Permissions::from_mode(0o644)).unwrap();
        let args_fix = DoctorArgs {
            fix: true,
            check_update: false,
            json: true,
        };
        let (code2, report2) = doctor_core(&paths, &cfg, &args_fix, &env);
        assert_eq!(code2, 1);
        let fixed: Vec<&str> = report2["fixed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(fixed.iter().any(|d| d.contains("config.json")));
        assert!(fixed.iter().any(|d| d.contains("广告")));
        assert_eq!(file_mode(&paths.config_json()), Some(0o600));
        assert_eq!(*env.rules_calls.borrow(), 1);
    }

    #[test]
    fn doctor_clean_report_is_ok() {
        let (_td, paths) = setup_paths();
        let mut cfg = write_cfg_with_ip_node(&paths);
        cfg["nodes"][0]["server"] = json!("node.example.test");
        config::save_cfg(&paths, &cfg).unwrap();
        fake_core(&paths);
        fs::create_dir_all(paths.assets_srss_dir()).unwrap();
        fs::write(
            paths.assets_srss_dir().join("geosite-category-ads-all.srs"),
            b"SRS",
        )
        .unwrap();

        let mut env = FakeEnv::default();
        env.notarized = false;
        env.doh = Ok((vec!["203.0.113.7".to_string()], Some(0)));
        env.sysproxy.insert(
            "Wi-Fi".to_string(),
            ServiceProxyState {
                enabled: true,
                server: "127.0.0.1".to_string(),
                port: "10808".to_string(),
                ..Default::default()
            },
        );
        let args = DoctorArgs {
            fix: false,
            check_update: false,
            json: true,
        };
        let (code, report) = doctor_core(&paths, &cfg, &args, &env);
        assert_eq!(code, 0);
        assert_eq!(report["ok"], true);
        assert_eq!(report["problems"], 0);
        assert!(report["fixable"].as_array().unwrap().is_empty());
        let checks = report["checks"].as_array().unwrap();
        assert!(checks
            .iter()
            .any(|c| c["label"] == "内核" && c["level"] == "info"));
        assert!(checks.iter().any(|c| c["label"] == "广告拦截"
            && c["level"] == "ok"
            && c["detail"].as_str().unwrap().contains("规则集就绪")));
        assert!(checks.iter().any(|c| c["label"] == "引导 DoH"
            && c["level"] == "ok"
            && c["detail"].as_str().unwrap().contains("node.example.test → 203.0.113.7")));
        assert!(checks.iter().any(|c| c["label"] == "系统代理"
            && c["level"] == "ok"
            && c["detail"].as_str().unwrap().contains("指向本工具")));
    }

    #[test]
    fn doctor_reports_runtime_problems_and_fixes() {
        let (_td, paths) = setup_paths();
        let mut cfg = write_cfg_with_ip_node(&paths);
        cfg["client"]["tun"]["enabled"] = json!(true);
        config::save_cfg(&paths, &cfg).unwrap();
        fake_core(&paths);
        // 日志 0600 + 最近一条真实报错
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        fs::write(
            paths.singbox_log(),
            format!("{ts} ERROR dial tcp 203.0.113.9:443: i/o timeout\n"),
        )
        .unwrap();
        fs::set_permissions(paths.singbox_log(), fs::Permissions::from_mode(0o600)).unwrap();
        // 系统代理备份残留
        fs::write(paths.sysproxy_backup(), b"{}").unwrap();

        let mut env = FakeEnv::default();
        env.root = true; // 允许 TUN 模式下执行 apply
        *env.pid.borrow_mut() = Some(4242);
        env.listeners = vec![9999];
        env.ps_output = "/usr/bin/nginx\n".to_string();
        env.pgrep_output = "1111 v2rayN\n".to_string();
        *env.dns_bad.borrow_mut() = vec!["Wi-Fi".to_string()];
        env.applied = apply::AppliedStatus {
            at: Some("2026-12-20 10:00:00".to_string()),
            pid: Some(4242),
            core_version: "1.12.12".to_string(),
            cold: vec![apply::ColdChange {
                key: "dns".to_string(),
                label: "DNS 服务器与规则骨架".to_string(),
            }],
            drift: vec!["pc-proxy-domains".to_string()],
            baseline: false,
        };
        let args = DoctorArgs {
            fix: false,
            check_update: false,
            json: true,
        };
        let (code, report) = doctor_core(&paths, &cfg, &args, &env);
        // port 1 + v2rayN 1 + TUN 1 + 系统 DNS 1 + 日志 1 = 5
        assert_eq!(report["problems"], 5, "问题数不符：{report}");
        assert_eq!(code, 5);
        assert_eq!(report["ok"], false);
        let checks = report["checks"].as_array().unwrap();
        let has = |label: &str, level: &str, needle: &str| {
            checks.iter().any(|c| {
                c["label"] == label
                    && c["level"] == level
                    && c["detail"].as_str().unwrap().contains(needle)
            })
        };
        assert!(has("端口", "err", "被其他进程占用"));
        assert!(has("v2rayN", "warn", "检测到 v2rayN 正在运行"));
        assert!(has("应用状态", "warn", "有改动还没生效"));
        assert!(has("应用状态", "warn", "运行时规则集与内核已载入的不一致"));
        assert!(has("TUN", "err", "流量可能绕过内核泄漏"));
        assert!(has("系统 DNS", "err", "系统 DNS 没指向 TUN（Wi-Fi）"));
        assert!(has("日志", "err", "真实报错"));
        assert!(has("系统代理备份", "warn", "接管前的设置还没还原"));

        let kinds: Vec<&str> = report["fixable"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["kind"].as_str().unwrap())
            .collect();
        for want in ["apply", "dns", "sysproxy", "rules"] {
            assert!(kinds.contains(&want), "缺可修项 {want}：{kinds:?}");
        }

        // --fix 真执行：dns/sysproxy/rules/apply 都修好并如实记录
        let args_fix = DoctorArgs {
            fix: true,
            check_update: false,
            json: true,
        };
        let (_, report2) = doctor_core(&paths, &cfg, &args_fix, &env);
        let fixed: Vec<&str> = report2["fixed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(fixed.iter().any(|d| d.contains("DNS 指回 TUN")));
        assert!(fixed.iter().any(|d| d.contains("系统代理还原")));
        assert!(fixed.iter().any(|d| d.contains("待生效的改动")));
        assert_eq!(*env.dns_override_calls.borrow(), 1);
        assert_eq!(*env.sysproxy_off_calls.borrow(), 1);
        assert_eq!(*env.rules_calls.borrow(), 1);

        // TUN 模式下非 root 不执行 apply（只提示手动 sudo），不得记入 fixed
        *env.dns_bad.borrow_mut() = vec!["Wi-Fi".to_string()];
        env.root = false;
        let (_, report3) = doctor_core(&paths, &cfg, &args_fix, &env);
        let fixed3: Vec<&str> = report3["fixed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(!fixed3.iter().any(|d| d.contains("待生效的改动")), "非 root 不应修 apply：{fixed3:?}");
        assert!(fixed3.iter().any(|d| d.contains("DNS 指回 TUN")));
    }

    #[test]
    fn doctor_checks_api_sysproxy_doh_and_update() {
        let (_td, paths) = setup_paths();
        let mut cfg = write_cfg_with_ip_node(&paths);
        cfg["nodes"][0]["server"] = json!("node.example.test");
        config::save_cfg(&paths, &cfg).unwrap();
        fake_core(&paths);

        let mut env = FakeEnv::default();
        *env.pid.borrow_mut() = Some(4242);
        env.port_open = true;
        env.api = ApiProbe::Open;
        env.sysproxy.insert(
            "Ethernet".to_string(),
            ServiceProxyState {
                enabled: true,
                server: "10.0.0.1".to_string(),
                port: "8080".to_string(),
                ..Default::default()
            },
        );
        env.doh = Ok((Vec::new(), Some(3)));
        env.update = ("9.9.9".to_string(), true, String::new());
        let args = DoctorArgs {
            fix: false,
            check_update: true,
            json: true,
        };
        let (_, report) = doctor_core(&paths, &cfg, &args, &env);
        // api 裸奔 1 + DoH 无 A 记录 1 = 2
        assert_eq!(report["problems"], 2, "问题数不符：{report}");
        let checks = report["checks"].as_array().unwrap();
        let has = |label: &str, level: &str, needle: &str| {
            checks.iter().any(|c| {
                c["label"] == label
                    && c["level"] == level
                    && c["detail"].as_str().unwrap().contains(needle)
            })
        };
        assert!(has("端口", "ok", "端口 10808 由本工具的实例监听（pid 4242）"));
        assert!(has("Clash API", "err", "无需鉴权即可访问"));
        assert!(has("系统代理", "warn", "系统代理指向别处"));
        assert!(has("引导 DoH", "warn", "未返回 node.example.test 的 A 记录（status=3）"));
        assert!(has("版本检查", "warn", "有新版本"));
        assert!(report["fixable"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["kind"] == "api"));

        let args_fix = DoctorArgs {
            fix: true,
            check_update: false,
            json: true,
        };
        let (_, report2) = doctor_core(&paths, &cfg, &args_fix, &env);
        let fixed: Vec<&str> = report2["fixed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(fixed.iter().any(|d| d.contains("clash api 加 secret")));
        assert_eq!(*env.write_config_calls.borrow(), 1);
    }

    #[test]
    fn doctor_update_skip_is_info() {
        let (_td, paths) = setup_paths();
        let cfg = write_cfg_with_ip_node(&paths);
        fake_core(&paths);
        let mut env = FakeEnv::default();
        env.update = (String::new(), false, "发布源不可达".to_string());
        let args = DoctorArgs {
            fix: false,
            check_update: true,
            json: true,
        };
        let (_, report) = doctor_core(&paths, &cfg, &args, &env);
        let checks = report["checks"].as_array().unwrap();
        assert!(checks.iter().any(|c| c["label"] == "版本检查"
            && c["level"] == "info"
            && c["detail"].as_str().unwrap().contains("版本检查跳过")));
    }

    #[test]
    fn wake_no_reload_writes_state() {
        let (_td, paths) = setup_paths();
        write_cfg_with_ip_node(&paths);
        let env = FakeEnv::default();
        *env.pid.borrow_mut() = Some(4242);
        let args = WakeArgs {
            gap: 120.0,
            no_reload: true,
            no_trim: false,
            restart_if_unhealthy: true,
            quiet: true,
            json: true,
        };
        let r1 = wake_core(&paths, &args, &env);
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["core"], true);
        assert_eq!(r1["reloaded"], false);
        assert_eq!(r1["skipped"], "带 --no-reload");
        assert_eq!(r1["slept"], 120);
        assert_eq!(r1["trimmed"], 0);
        assert!(r1.get("downtime_ms").is_some());
        // 对齐 WakeOutcome：reloaded/trimmed/skipped 三个读取字段
        assert_eq!(r1["reloaded"].as_bool(), Some(false));
        assert_eq!(r1["trimmed"].as_u64(), Some(0));
        assert_eq!(r1["skipped"].as_str(), Some("带 --no-reload"));
        assert_eq!(*env.restart_calls.borrow(), 0, "--no-reload 不得碰内核");

        let wake_file = paths.wake_file();
        let text = fs::read_to_string(&wake_file).unwrap();
        let state: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(state["reloaded"], false);
        assert_eq!(state["slept"], 120);
        assert_eq!(state["trimmed"], 0);
        assert_eq!(state["count"], 1);
        assert_eq!(state["at"].as_str().unwrap().len(), 19);
        assert!(state.get("needs_recovery").is_none());
        assert!(state.get("last_restart").is_none());
        assert_eq!(file_mode(&wake_file), Some(0o600));

        // 第二次开头：count 累加
        let _ = wake_core(&paths, &args, &env);
        let state2: Value = serde_json::from_str(&fs::read_to_string(&wake_file).unwrap()).unwrap();
        assert_eq!(state2["count"], 2);

        // 公开入口：json + quiet 只输出 JSON 行并返回 0，状态同样落盘
        assert_eq!(cmd_wake_with(&paths, &args, &env), 0);
        let state3: Value = serde_json::from_str(&fs::read_to_string(&wake_file).unwrap()).unwrap();
        assert_eq!(state3["count"], 3);
    }

    #[test]
    fn wake_restart_when_unhealthy_and_throttles() {
        let (_td, paths) = setup_paths();
        write_cfg_with_ip_node(&paths);
        let env = FakeEnv::default();
        *env.pid.borrow_mut() = Some(4242);
        *env.delays.borrow_mut() = vec![None, None];
        *env.restart_results.borrow_mut() = vec![
            apply::RestartResult {
                ok: true,
                state: "restarted".to_string(),
                detail: String::new(),
                downtime_ms: Some(321),
            },
            apply::RestartResult {
                ok: true,
                state: "restarted".to_string(),
                detail: String::new(),
                downtime_ms: Some(200),
            },
        ];
        let args = WakeArgs {
            gap: 300.0,
            no_reload: false,
            no_trim: false,
            restart_if_unhealthy: true,
            quiet: true,
            json: true,
        };
        let r1 = wake_core(&paths, &args, &env);
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["core"], true);
        assert_eq!(r1["reloaded"], true);
        assert_eq!(r1["downtime_ms"], 321);
        assert_eq!(r1["slept"], 300);
        assert_eq!(*env.delay_calls.borrow(), 2, "两次探测才判定不通");
        assert_eq!(*env.sleep_calls.borrow(), 1, "两次探测间等 2s");
        assert_eq!(*env.restart_calls.borrow(), 1);
        let log = fs::read_to_string(paths.singbox_log()).unwrap();
        assert!(log.contains("--- wake"), "日志里应有 wake 标记");
        assert!(log.contains("已预检重启内核"));
        let state: Value =
            serde_json::from_str(&fs::read_to_string(paths.wake_file()).unwrap()).unwrap();
        assert!(state.get("last_restart").and_then(Value::as_f64).is_some());
        assert!(state.get("last_reload").and_then(Value::as_f64).is_some());

        // 紧接第二次：20s 节流，不再重启
        let r2 = wake_core(&paths, &args, &env);
        assert_eq!(r2["reloaded"], false);
        assert!(r2["skipped"].as_str().unwrap().contains("不足"));
        assert_eq!(*env.restart_calls.borrow(), 1);
    }

    #[test]
    fn wake_healthy_probe_does_not_restart() {
        let (_td, paths) = setup_paths();
        write_cfg_with_ip_node(&paths);
        let env = FakeEnv::default();
        *env.pid.borrow_mut() = Some(4242);
        *env.delays.borrow_mut() = vec![Some(30)];
        let args = WakeArgs {
            gap: 30.0,
            no_reload: false,
            no_trim: true,
            restart_if_unhealthy: true,
            quiet: true,
            json: true,
        };
        let r = wake_core(&paths, &args, &env);
        assert_eq!(r["reloaded"], false);
        assert!(r["skipped"].as_str().unwrap().contains("健康"));
        assert_eq!(*env.restart_calls.borrow(), 0);
        assert_eq!(*env.delay_calls.borrow(), 1);
    }

    #[test]
    fn wake_recovers_and_keeps_needs_recovery_on_failure() {
        let (_td, paths) = setup_paths();
        write_cfg_with_ip_node(&paths);
        // 上次失败、内核停住 → needs_recovery=true
        fs::write(paths.wake_file(), br#"{"needs_recovery": true, "count": 4}"#).unwrap();
        let env = FakeEnv::default(); // running_pid = None
        *env.restart_results.borrow_mut() = vec![apply::RestartResult {
            ok: true,
            state: "restarted".to_string(),
            detail: String::new(),
            downtime_ms: Some(88),
        }];
        let args = WakeArgs {
            gap: 0.0,
            no_reload: false,
            no_trim: true,
            restart_if_unhealthy: true,
            quiet: true,
            json: true,
        };
        let r = wake_core(&paths, &args, &env);
        assert_eq!(r["ok"], true);
        assert_eq!(r["reloaded"], true);
        assert_eq!(r["downtime_ms"], 88);
        assert_eq!(*env.restart_calls.borrow(), 1);
        let state: Value =
            serde_json::from_str(&fs::read_to_string(paths.wake_file()).unwrap()).unwrap();
        assert!(state.get("needs_recovery").is_none(), "恢复成功后清掉标记");
        assert_eq!(state["count"], 5);

        // 恢复失败（state=failed）→ 保留 needs_recovery 并如实报 skipped
        fs::write(paths.wake_file(), br#"{"needs_recovery": true}"#).unwrap();
        *env.restart_results.borrow_mut() = vec![apply::RestartResult {
            ok: false,
            state: "failed".to_string(),
            detail: "（测试）新配置起不来".to_string(),
            downtime_ms: None,
        }];
        let r_fail = wake_core(&paths, &args, &env);
        assert_eq!(r_fail["ok"], false);
        assert_eq!(r_fail["reloaded"], false);
        let skipped = r_fail["skipped"].as_str().unwrap();
        assert!(skipped.contains("恢复启动没做成"));
        assert!(skipped.contains("起不来"));
        let state_fail: Value =
            serde_json::from_str(&fs::read_to_string(paths.wake_file()).unwrap()).unwrap();
        assert_eq!(state_fail["needs_recovery"], true);

        // 没有 needs_recovery 且内核没跑 → 不尝试重启
        fs::write(paths.wake_file(), br#"{"count": 1}"#).unwrap();
        let before = *env.restart_calls.borrow();
        let r_idle = wake_core(&paths, &args, &env);
        assert_eq!(r_idle["reloaded"], false);
        assert_eq!(r_idle["skipped"], "内核没在跑");
        assert_eq!(*env.restart_calls.borrow(), before);
    }

    #[test]
    fn import_reads_v2rayn_sqlite_json() {
        if !Path::new(SQLITE3).exists() {
            return;
        }
        let (_td, paths) = setup_paths();
        let db = paths.root.join("guiNDB.db");
        let sql = "CREATE TABLE ProfileItem(ConfigType INTEGER, Remarks TEXT, Address TEXT, Port INTEGER, Id TEXT, StreamSecurity TEXT, Sni TEXT, AllowInsecure INTEGER, Fingerprint TEXT, PublicKey TEXT, ShortId TEXT, Flow TEXT, Network TEXT, Path TEXT); \
INSERT INTO ProfileItem VALUES(4,'jp-node','203.0.113.5',443,'uuid-1','tls','sni.example',0,'','','','','tcp',''); \
INSERT INTO ProfileItem VALUES(7,'hy2-node','203.0.113.6',8443,'pw-1','tls','sni2.example',1,'fp','pubkey','ab','','udp','obfspw'); \
INSERT INTO ProfileItem VALUES(6,'wg','203.0.113.7',51820,'k','','',0,'','','','','',''); \
INSERT INTO ProfileItem VALUES(1,'jp-node','203.0.113.8',443,'dup','','',0,'','','','','','');";
        let (rc, o) = io_utils::run_cmd(
            &[
                SQLITE3.to_string(),
                db.to_string_lossy().into_owned(),
                sql.to_string(),
            ],
            10,
        );
        assert_eq!(rc, 0, "sqlite3 建库失败：{o}");
        let code = cmd_import(
            &paths,
            &ImportArgs {
                db: Some(db.to_string_lossy().into_owned()),
            },
        );
        assert_eq!(code, 0);
        let cfg = config::load_cfg(&paths, false).unwrap();
        let nodes = cfg["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2, "wireguard 不支持、重复名跳过");
        assert_eq!(nodes[0]["name"], "jp-node");
        assert_eq!(nodes[0]["type"], "vless");
        assert_eq!(nodes[0]["uuid"], "uuid-1");
        assert_eq!(nodes[0]["sni"], "sni.example");
        assert_eq!(nodes[0]["insecure"], false);
        assert_eq!(nodes[0]["port"], 443);
        assert_eq!(nodes[1]["type"], HY2_TYPE);
        assert_eq!(nodes[1].get(PASSWORD_KEY), Some(&json!("pw-1")));
        assert_eq!(nodes[1]["sni"], "sni2.example");
        assert_eq!(nodes[1]["insecure"], true);
        assert_eq!(nodes[1]["fingerprint"], "fp");
        assert_eq!(nodes[1]["public_key"], "pubkey");
        assert_eq!(nodes[1]["short_id"], "ab");
        assert_eq!(nodes[1]["obfs"], "salamander");
        assert_eq!(
            nodes[1].get(format!("obfs_{PASSWORD_KEY}")),
            Some(&json!("obfspw"))
        );
        assert_eq!(nodes[1]["up_mbps"], 50);
        assert_eq!(nodes[1]["down_mbps"], 50);
        assert_eq!(cfg["active"], "jp-node");

        // 缺库时退出码 1
        let missing = cmd_import(
            &paths,
            &ImportArgs {
                db: Some("/nonexistent/guiNDB.db".to_string()),
            },
        );
        assert_eq!(missing, 1);
    }
}
