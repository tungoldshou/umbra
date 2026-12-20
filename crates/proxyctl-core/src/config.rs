//! 配置模型：`nodes.json` 的加载/保存、默认配置、覆盖项、节点校验与辅助判断。
//!
//! 对齐 Python `proxyctl` 的 `DEFAULT_CFG` / `load_cfg` / `save_cfg` 语义：
//! 未知字段保留、损坏时回退 `.bak`、0600 原子写入。

use crate::io_utils::{run_cmd, secure_write};
use crate::paths::Paths;
use anyhow::{anyhow, bail, Context, Result};
use once_cell::sync::Lazy;
use rand::RngCore;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

pub const DEFAULT_AI_DOMAINS: &[&str] = &[
    "openai.com",
    "chatgpt.com",
    "oaistatic.com",
    "oaiusercontent.com",
    "anthropic.com",
    "claude.ai",
    "claude.com",
    "gemini.google.com",
    "generativelanguage.googleapis.com",
    "aistudio.google.com",
    "grok.com",
    "x.ai",
    "perplexity.ai",
    "cursor.sh",
    "cursor.com",
    "copilot.github.com",
    "api.githubcopilot.com",
    "poe.com",
    "groq.com",
    "openrouter.ai",
];

pub const APPLE_PROXY_EXCLUSIONS: &[&str] = &[
    "mask.icloud.com",
    "mask-h2.icloud.com",
    "apple.news",
    "news.apple.com",
];

pub const APPLE_CN_DIRECT_DOMAINS: &[&str] = &[
    "apple.com",
    "icloud.com",
    "icloud-content.com",
    "mzstatic.com",
    "cdn-apple.com",
    "aaplimg.com",
    "apple-cloudkit.com",
    "me.com",
    "push.apple.com",
];

/// Python 真值语义：None/null、false、0、空串、空数组、空对象为假。
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// 对齐 `dict.get(key, default)` 的语义：只有键缺失才用 default；
/// 键存在但值为 null 时按假值处理。
pub fn truthy_default(v: Option<&Value>, default: bool) -> bool {
    match v {
        None => default,
        Some(v) => truthy(Some(v)),
    }
}

pub fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// `x or default` 语义（用于字符串字段）。
pub fn or_default_string(v: Option<&Value>, default: &str) -> String {
    match v {
        Some(val) if truthy(Some(val)) => value_to_string(val),
        _ => default.to_string(),
    }
}

pub fn value_to_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|x| x as i64))
            .or_else(|| n.as_f64().map(|x| x as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        _ => None,
    }
}

pub fn value_strings(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

pub fn raw_vec(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    }
}

/// Python `json.dumps(..., ensure_ascii=False, indent=2) + "\n"` 的等价物。
pub fn pretty_json(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".to_string());
    s.push('\n');
    s
}

pub fn v2rayn_home() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join("Library")
        .join("Application Support")
        .join("v2rayN")
}

/// 完全对齐 Python `DEFAULT_CFG`。
pub fn default_cfg() -> Value {
    json!({
        "core": {
            "path": "bin/sing-box",
            "source": v2rayn_home().join("bin").join("sing_box").join("sing-box").to_string_lossy(),
        },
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
            "log_max_mb": 8,
            "cn_direct": true,
            "apple_cn_direct": true,
            "ad_block": true,
            "block_quic": true,
            "auto_group": true,
            "ai_group": true,
            "ai_node": "",
            "direct_domains": ["opencode.ai", "z.ai", "zcode-ai.com", "bigmodel.cn", "chatglm.site"],
            "proxy_domains": ["googleapis.cn", "gstatic.com"],
            "ai_domains": DEFAULT_AI_DOMAINS,
            "direct_processes": [],
            "proxy_processes": [],
            "ai": {"provider": "openai", "endpoint": "", "model": "", "api_key": ""},
            "tun": {"enabled": false, "dns_addr": "172.19.0.2", "block_ipv6": true}
        },
        "nodes": [],
        "active": ""
    })
}

fn merge_value(dst: &mut Value, src: &Value) {
    if let (Some(dst_map), Some(src_map)) = (dst.as_object_mut(), src.as_object()) {
        for (k, v) in src_map {
            if v.is_object() && dst_map.get(k).map(|x| x.is_object()).unwrap_or(false) {
                if let Some(slot) = dst_map.get_mut(k) {
                    merge_value(slot, v);
                }
            } else {
                dst_map.insert(k.clone(), v.clone());
            }
        }
    } else {
        *dst = src.clone();
    }
}

fn read_json_file(path: &std::path::Path) -> std::result::Result<Value, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())
}

/// 加载 `nodes.json`，缺失时按 `create` 决定报错或创建默认配置。
/// 损坏时回退 `.bak`，两者都不可用时带证据报错，绝不静默清空。
pub fn load_cfg(paths: &Paths, create: bool) -> Result<Value> {
    let cfg_path = paths.nodes_json();
    if !cfg_path.exists() {
        if !create {
            bail!(
                "配置文件不存在：{}\n先跑：proxyctl setup",
                cfg_path.display()
            );
        }
        let def = default_cfg();
        save_cfg(paths, &def)?;
    }
    let parsed = match read_json_file(&cfg_path) {
        Ok(v) => v,
        Err(e) => {
            let bak = cfg_path.with_file_name(format!(
                "{}.bak",
                cfg_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("nodes.json")
            ));
            match read_json_file(&bak) {
                Ok(v) => {
                    eprintln!(
                        "nodes.json 损坏（{e}），已用备份恢复：{}",
                        bak.display()
                    );
                    let _ = fs::rename(&bak, &cfg_path);
                    v
                }
                Err(_) => {
                    bail!(
                        "配置文件损坏：{}\n  原因：{e}\n  也没有可用的备份：{}\n  节点凭据只在这个文件里，先手工修复或从 backups/ 恢复，别直接删掉",
                        cfg_path.display(),
                        bak.display()
                    );
                }
            }
        }
    };
    if !parsed.is_object() {
        bail!(
            "配置文件损坏：{}\n  原因：顶层不是 JSON 对象",
            cfg_path.display()
        );
    }
    let mut base = default_cfg();
    merge_value(&mut base, &parsed);
    Ok(base)
}

/// 原子保存 `nodes.json`（0600），替换前把旧内容留成 `.bak`。
pub fn save_cfg(paths: &Paths, cfg: &Value) -> Result<()> {
    let cfg_path = paths.nodes_json();
    if cfg_path.exists() {
        if let Ok(old) = fs::read_to_string(&cfg_path) {
            let bak = cfg_path.with_file_name(format!(
                "{}.bak",
                cfg_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("nodes.json")
            ));
            let _ = secure_write(&bak, old.as_bytes());
        }
    }
    let tmp = cfg_path.with_file_name("nodes.json.tmp");
    secure_write(&tmp, pretty_json(cfg).as_bytes())?;
    fs::rename(&tmp, &cfg_path)
        .with_context(|| format!("原子替换配置文件失败：{}", cfg_path.display()))?;
    Ok(())
}

/// 后台动作使用：文件不存在或损坏时返回 None，而不是让整体失败。
pub fn try_load_cfg(paths: &Paths) -> Option<Value> {
    if !paths.nodes_json().exists() {
        return None;
    }
    load_cfg(paths, false).ok()
}

/// 读取 `runtime/overrides.json`，异常返回空对象。
pub fn overrides(paths: &Paths) -> Value {
    let p = paths.runtime_dir().join("overrides.json");
    if p.exists() {
        if let Ok(text) = fs::read_to_string(&p) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if v.is_object() {
                    return v;
                }
            }
        }
    }
    json!({})
}

fn port_from(v: Option<&Value>, fallback: Option<&Value>, default: u16) -> u16 {
    let raw = v.filter(|x| !x.is_null()).or(fallback);
    raw.and_then(value_to_i64)
        .map(|n| n.clamp(0, u16::MAX as i64) as u16)
        .unwrap_or(default)
}

/// 生效端口（overrides 覆盖优先）。
pub fn eff_port_with(cfg: &Value, ov: &Value) -> u16 {
    let fallback = cfg
        .get("client")
        .and_then(|c| c.get("mixed_port"));
    port_from(ov.get("mixed_port"), fallback, 10808)
}

pub fn eff_port(paths: &Paths, cfg: &Value) -> u16 {
    eff_port_with(cfg, &overrides(paths))
}

pub fn eff_api_port_with(cfg: &Value, ov: &Value) -> u16 {
    let fallback = cfg.get("client").and_then(|c| c.get("api_port"));
    port_from(ov.get("api_port"), fallback, 10813)
}

pub fn eff_api_port(paths: &Paths, cfg: &Value) -> u16 {
    eff_api_port_with(cfg, &overrides(paths))
}

pub fn node_by_name<'a>(cfg: &'a Value, name: &str) -> Option<&'a Value> {
    cfg.get("nodes")
        .and_then(|n| n.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|n| n.get("name").and_then(|x| x.as_str()) == Some(name))
        })
}

pub fn active_node<'a>(paths: &Paths, cfg: &'a Value) -> Option<&'a Value> {
    let ov = overrides(paths);
    let name = ov
        .get("active")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            cfg.get("active")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        });
    if let Some(name) = name {
        if let Some(n) = node_by_name(cfg, name) {
            return Some(n);
        }
    }
    cfg.get("nodes")
        .and_then(|n| n.as_array())
        .and_then(|arr| arr.first())
}

pub fn enabled_nodes(cfg: &Value) -> Vec<&Value> {
    cfg.get("nodes")
        .and_then(|n| n.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|n| !truthy(n.get("disabled")))
                .collect()
        })
        .unwrap_or_default()
}

pub fn is_ip(s: &str) -> bool {
    s.parse::<std::net::IpAddr>().is_ok()
}

pub fn is_ipv6(s: &str) -> bool {
    matches!(s.parse::<std::net::IpAddr>(), Ok(std::net::IpAddr::V6(_)))
}

pub fn validate_node(n: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    if !truthy(n.get("name")) {
        problems.push("缺少 name".to_string());
    }
    if !truthy(n.get("server")) {
        problems.push("缺少 server".to_string());
    }
    if !truthy(n.get("port")) {
        problems.push("缺少 port".to_string());
    }
    let t = n.get("type").and_then(|v| v.as_str());
    match t {
        Some("hysteria2") => {
            if !truthy(n.get("password")) {
                problems.push("hysteria2 缺少 password".to_string());
            }
        }
        Some("vless") => {
            if !truthy(n.get("uuid")) {
                problems.push("vless 缺少 uuid".to_string());
            }
        }
        Some("trojan") => {
            if !truthy(n.get("password")) {
                problems.push("trojan 缺少 password".to_string());
            }
        }
        Some("shadowsocks") | Some("ss") => {
            if !truthy(n.get("password")) {
                problems.push("shadowsocks 缺少 password".to_string());
            }
        }
        Some("vmess") => {
            if !truthy(n.get("uuid")) {
                problems.push("vmess 缺少 uuid".to_string());
            }
        }
        _ => {}
    }
    problems
}

/// Clash API 的 bearer secret：读取或自动生成并 0600 写入 `runtime/api_secret`。
pub fn api_secret(paths: &Paths, create: bool) -> Result<String> {
    let p = paths.api_secret_file();
    if let Ok(s) = fs::read_to_string(&p) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return Ok(s);
        }
    }
    if !create {
        return Ok(String::new());
    }
    let mut buf = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut buf);
    let s = hex::encode(buf);
    secure_write(&p, format!("{s}\n").as_bytes())?;
    Ok(s)
}

/// 内核路径：相对路径相对 ROOT 解析。
pub fn core_path(paths: &Paths, cfg: &Value) -> PathBuf {
    if let Ok(trusted) = std::env::var("PROXYCTL_TRUSTED_CORE") {
        let trusted = trusted.trim();
        if !trusted.is_empty() && unsafe { libc::geteuid() } == 0 {
            return PathBuf::from(trusted);
        }
    }
    let raw = cfg
        .get("core")
        .and_then(|c| c.get("path"))
        .and_then(|v| v.as_str())
        .unwrap_or("bin/sing-box");
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        paths.root.join(p)
    }
}

pub fn tun_iface() -> &'static str {
    if cfg!(target_os = "macos") {
        "utun9"
    } else {
        "proxyctl-tun"
    }
}

pub fn tun_configured(cfg: &Value) -> bool {
    truthy(
        cfg.get("client")
            .and_then(|c| c.get("tun"))
            .and_then(|t| t.get("enabled")),
    )
}

static VERSION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\bversion\s+v?(\d+)\.(\d+)(?:\.(\d+))?").expect("valid version regex")
});
type VersionKey = (String, u128, u64);
type VersionVal = Option<(u32, u32, u32)>;
static CORE_VER_CACHE: Lazy<Mutex<HashMap<VersionKey, VersionVal>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// 内核版本 `(major, minor, patch)`；拿不到返回 None（调用方按「支持」处理）。
pub fn core_version_tuple(paths: &Paths, cfg: &Value) -> Option<(u32, u32, u32)> {
    let core = core_path(paths, cfg);
    let meta = fs::metadata(&core).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = (
        core.to_string_lossy().to_string(),
        mtime,
        meta.len(),
    );
    if let Ok(cache) = CORE_VER_CACHE.lock() {
        if let Some(v) = cache.get(&key) {
            return *v;
        }
    }
    let mut ver = None;
    let (rc, out) = run_cmd(&[core.to_string_lossy().to_string(), "version".to_string()], 10);
    if rc == 0 {
        if let Some(m) = VERSION_RE.captures(&out) {
            let major = m.get(1).and_then(|x| x.as_str().parse().ok());
            let minor = m.get(2).and_then(|x| x.as_str().parse().ok());
            let patch = m
                .get(3)
                .and_then(|x| x.as_str().parse().ok())
                .unwrap_or(0);
            if let (Some(a), Some(b)) = (major, minor) {
                ver = Some((a, b, patch));
            }
        }
    }
    if let Ok(mut cache) = CORE_VER_CACHE.lock() {
        cache.insert(key, ver);
    }
    ver
}

pub(crate) fn require_str<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("缺少字段：{key}"))
}

pub(crate) fn require_value<'a>(obj: &'a Value, key: &str) -> Result<&'a Value> {
    obj.get(key).ok_or_else(|| anyhow!("缺少字段：{key}"))
}
