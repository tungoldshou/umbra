//! sing-box 配置渲染：出站、DNS、动态规则集文件、路由规则与完整配置。

use crate::config::{
    active_node, api_secret, core_version_tuple, eff_api_port, eff_port, enabled_nodes,
    is_ip, is_ipv6, or_default_string, pretty_json, raw_vec, require_str, require_value,
    truthy, truthy_default, tun_iface, validate_node, value_to_i64, value_to_string, APPLE_CN_DIRECT_DOMAINS,
    APPLE_PROXY_EXCLUSIONS,
};
use crate::io_utils::{atomic_write, sha256_text};
use crate::paths::Paths;
use crate::routing::{norm_domain, norm_process};
use anyhow::{bail, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const RS_PROXY: &str = "pc-proxy-domains";
pub const RS_DIRECT: &str = "pc-direct-domains";
pub const RS_AI: &str = "pc-ai-domains";
pub const RS_PROXY_PROC: &str = "pc-proxy-processes";
pub const RS_DIRECT_PROC: &str = "pc-direct-processes";
pub const DYNAMIC_DOMAIN_RS: &[&str] = &[RS_PROXY, RS_DIRECT, RS_AI];
pub const DYNAMIC_PROCESS_RS: &[&str] = &[RS_PROXY_PROC, RS_DIRECT_PROC];
pub const RULE_FILE_ORDER: &[&str] = &[
    RS_PROXY,
    RS_DIRECT,
    RS_AI,
    RS_PROXY_PROC,
    RS_DIRECT_PROC,
];
/// 1.11 起 source 格式稳定。
pub const CORE_RS_MIN: (u32, u32, u32) = (1, 11, 0);

pub fn ruleset_dir(paths: &Paths) -> PathBuf {
    paths.ruleset_dir()
}

pub fn ruleset_path(paths: &Paths, tag: &str) -> PathBuf {
    ruleset_dir(paths).join(format!("{tag}.json"))
}

pub fn dynamic_rule_sets(paths: &Paths, cfg: &Value) -> bool {
    match core_version_tuple(paths, cfg) {
        None => true,
        Some(v) => v >= CORE_RS_MIN,
    }
}

pub fn domains_of(cfg: &Value, key: &str) -> Vec<String> {
    let vals = cfg
        .get("client")
        .and_then(|c| c.get(key))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut set = BTreeSet::new();
    for x in vals {
        if let Some(s) = x.as_str() {
            let d = norm_domain(s);
            if !d.is_empty() {
                set.insert(d);
            }
        }
    }
    set.into_iter().collect()
}

pub fn processes_of(cfg: &Value, key: &str) -> Vec<String> {
    let vals = cfg
        .get("client")
        .and_then(|c| c.get(key))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut set = BTreeSet::new();
    for x in vals {
        if let Some(s) = x.as_str() {
            let p = norm_process(s);
            if !p.is_empty() {
                set.insert(p);
            }
        }
    }
    set.into_iter().collect()
}

/// 渲染五个运行时规则集文件：`{tag: (path, text)}`。
#[derive(serde::Serialize)]
struct RuleSetFileDoc<'a> {
    version: u32,
    rules: &'a Value,
}

fn format_ruleset_doc(rules: &Value) -> String {
    let doc = RuleSetFileDoc { version: 3, rules };
    let mut s = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string());
    s.push('\n');
    s
}

pub fn render_rule_files(paths: &Paths, cfg: &Value) -> BTreeMap<String, (PathBuf, String)> {
    let mut out = BTreeMap::new();
    let mut domain_specs: Vec<(&str, &str)> = vec![
        (RS_PROXY, "proxy_domains"),
        (RS_DIRECT, "direct_domains"),
    ];
    let ai_group = cfg
        .get("client")
        .map(|c| truthy_default(c.get("ai_group"), true))
        .unwrap_or(true);
    if ai_group {
        domain_specs.push((RS_AI, "ai_domains"));
    }
    for (tag, key) in domain_specs {
        let ds = domains_of(cfg, key);
        let rules = if ds.is_empty() {
            json!([])
        } else {
            let suffix: Vec<String> = ds.iter().map(|d| format!(".{d}")).collect();
            json!([{"domain": ds, "domain_suffix": suffix}])
        };
        let text = format_ruleset_doc(&rules);
        out.insert(tag.to_string(), (ruleset_path(paths, tag), text));
    }
    for (tag, key) in [
        (RS_PROXY_PROC, "proxy_processes"),
        (RS_DIRECT_PROC, "direct_processes"),
    ] {
        let ps = processes_of(cfg, key);
        let rules = if ps.is_empty() {
            json!([])
        } else {
            json!([{"process_name": ps}])
        };
        let text = format_ruleset_doc(&rules);
        out.insert(tag.to_string(), (ruleset_path(paths, tag), text));
    }
    out
}

/// 把动态名单落到 `runtime/rulesets/`，返回 `{tag: sha256}`。
/// 内容没变时不重写（保留 mtime，避免 fswatch 无谓重编译）。
pub fn write_rule_files(
    paths: &Paths,
    cfg: &Value,
    force: bool,
) -> Result<BTreeMap<String, String>> {
    let mut shas = BTreeMap::new();
    for (tag, (path, text)) in render_rule_files(paths, cfg) {
        let sha = sha256_text(&text);
        shas.insert(tag, sha.clone());
        if !force && path.exists() {
            if let Ok(bytes) = fs::read(&path) {
                let existing = String::from_utf8_lossy(&bytes);
                if sha256_text(&existing) == sha {
                    continue;
                }
            }
        }
        atomic_write(&path, text.as_bytes(), 0o600)?;
    }
    Ok(shas)
}

fn tls_basic(server: &str, n: &Value) -> Value {
    let sni = if truthy(n.get("sni")) {
        value_to_string(n.get("sni").unwrap())
    } else {
        server.to_string()
    };
    json!({
        "enabled": true,
        "server_name": sni,
        "insecure": truthy(n.get("insecure")),
    })
}

fn ws_transport(n: &Value) -> Value {
    let path = or_default_string(n.get("path"), "/");
    let mut headers = Map::new();
    if truthy(n.get("sni")) {
        if let Some(sni) = n.get("sni") {
            headers.insert("Host".to_string(), sni.clone());
        }
    }
    json!({
        "type": "ws",
        "path": path,
        "headers": Value::Object(headers),
    })
}

/// 渲染单个节点出站，覆盖全部支持协议与字段。
pub fn render_outbound(n: &Value) -> Result<Value> {
    let tag = require_str(n, "name")?.to_string();
    let server = require_str(n, "server")?.to_string();
    let port = value_to_i64(require_value(n, "port")?)
        .ok_or_else(|| anyhow::anyhow!("节点 {tag}: port 不是整数"))?;
    let t_val = n.get("type").cloned().unwrap_or(Value::Null);
    let t = t_val.as_str().unwrap_or("");
    let mut o = Map::new();
    o.insert("type".into(), t_val.clone());
    o.insert("tag".into(), json!(tag));
    o.insert("server".into(), json!(server));
    o.insert("server_port".into(), json!(port));

    match t {
        "hysteria2" => {
            o.insert(
                "password".into(),
                require_value(n, "password")?.clone(),
            );
            let sni = if truthy(n.get("sni")) {
                value_to_string(n.get("sni").unwrap())
            } else {
                String::new()
            };
            o.insert(
                "tls".into(),
                json!({
                    "enabled": true,
                    "server_name": sni,
                    "insecure": truthy(n.get("insecure")),
                }),
            );
            if truthy(n.get("up_mbps")) {
                if let Some(v) = n.get("up_mbps").and_then(value_to_i64) {
                    o.insert("up_mbps".into(), json!(v));
                }
            }
            if truthy(n.get("down_mbps")) {
                if let Some(v) = n.get("down_mbps").and_then(value_to_i64) {
                    o.insert("down_mbps".into(), json!(v));
                }
            }
            if truthy(n.get("obfs")) {
                o.insert(
                    "obfs".into(),
                    json!({
                        "type": n.get("obfs").cloned().unwrap_or(Value::Null),
                        "password": or_default_string(n.get("obfs_password"), ""),
                    }),
                );
            }
            if truthy(n.get("hop_interval")) {
                o.insert(
                    "hop_interval".into(),
                    json!(format!("{}s", value_to_string(n.get("hop_interval").unwrap()))),
                );
            }
            if truthy(n.get("server_ports")) {
                o.insert(
                    "server_ports".into(),
                    n.get("server_ports").cloned().unwrap_or(Value::Null),
                );
            }
            if truthy(n.get("realm")) {
                o.insert(
                    "realm".into(),
                    json!({
                        "enabled": true,
                        "server_url": n.get("realm").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
        }
        "vless" => {
            let uuid = require_value(n, "uuid")?.clone();
            o.insert("uuid".into(), uuid);
            if truthy(n.get("flow")) {
                o.insert("flow".into(), n.get("flow").unwrap().clone());
            }
            let mut tls = tls_basic(&server, n);
            if !matches!(n.get("fingerprint").and_then(Value::as_str), Some("none")) {
                let fp = n
                    .get("fingerprint")
                    .filter(|v| truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!("chrome"));
                tls["utls"] = json!({
                    "enabled": true,
                    "fingerprint": fp,
                });
            }
            if truthy(n.get("public_key")) {
                tls["reality"] = json!({
                    "enabled": true,
                    "public_key": n.get("public_key").cloned().unwrap_or(Value::Null),
                    "short_id": or_default_string(n.get("short_id"), ""),
                });
            }
            o.insert("tls".into(), tls);
            match n.get("transport").and_then(|v| v.as_str()) {
                Some("ws") => {
                    o.insert("transport".into(), ws_transport(n));
                }
                Some("grpc") => {
                    o.insert(
                        "transport".into(),
                        json!({"type": "grpc", "service_name": or_default_string(n.get("path"), "")}),
                    );
                }
                _ => {}
            }
        }
        "trojan" => {
            o.insert(
                "password".into(),
                require_value(n, "password")?.clone(),
            );
            let mut tls = tls_basic(&server, n);
            if !matches!(n.get("fingerprint").and_then(Value::as_str), Some("none")) {
                let fp = n
                    .get("fingerprint")
                    .filter(|v| truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!("chrome"));
                tls["utls"] = json!({"enabled": true, "fingerprint": fp});
            }
            o.insert("tls".into(), tls);
            if n.get("transport").and_then(|v| v.as_str()) == Some("ws") {
                o.insert("transport".into(), ws_transport(n));
            }
        }
        "shadowsocks" => {
            let method = match n.get("method") {
                Some(v) => v.clone(),
                None => json!("2022-blake3-aes-128-gcm"),
            };
            o.insert("method".into(), method);
            o.insert(
                "password".into(),
                require_value(n, "password")?.clone(),
            );
        }
        "vmess" => {
            let uuid = require_value(n, "uuid")?.clone();
            o.insert("uuid".into(), uuid);
            let security = match n.get("security") {
                Some(v) => v.clone(),
                None => json!("auto"),
            };
            o.insert("security".into(), security);
            let alter_id = n
                .get("alter_id")
                .and_then(value_to_i64)
                .unwrap_or(0);
            o.insert("alter_id".into(), json!(alter_id));
            if truthy(n.get("tls")) {
                o.insert("tls".into(), tls_basic(&server, n));
            }
            if n.get("transport").and_then(|v| v.as_str()) == Some("ws") {
                o.insert("transport".into(), ws_transport(n));
            }
        }
        "tuic" => {
            let uuid = require_value(n, "uuid")?.clone();
            o.insert("uuid".into(), uuid.clone());
            let password = if truthy(n.get("password")) {
                n.get("password").unwrap().clone()
            } else {
                uuid
            };
            o.insert("password".into(), password);
            if truthy(n.get("congestion_control")) {
                o.insert(
                    "congestion_control".into(),
                    n.get("congestion_control").unwrap().clone(),
                );
            }
            o.insert("tls".into(), tls_basic(&server, n));
        }
        "socks" | "http" => {
            if truthy(n.get("username")) {
                o.insert("username".into(), n.get("username").unwrap().clone());
                let password = if truthy(n.get("password")) {
                    n.get("password").unwrap().clone()
                } else {
                    json!("")
                };
                o.insert("password".into(), password);
            }
        }
        _ => {
            bail!(
                "节点 {}: 不支持的类型 {}",
                n.get("name")
                    .map(value_to_string)
                    .unwrap_or_else(|| "None".to_string()),
                value_to_string(&t_val)
            );
        }
    }
    Ok(Value::Object(o))
}

/// 内置 DoH 提供方域名 → IP，用于引导解析（hosts 型 DNS server）。
pub fn hosts_entries(cfg: &Value) -> Value {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let builtins: [(&str, &[&str]); 7] = [
        ("doh.pub", &["1.12.12.12", "120.53.53.53"]),
        ("dot.pub", &["1.12.12.12", "120.53.53.53"]),
        (
            "dns.alidns.com",
            &["223.5.5.5", "223.6.6.6", "2400:3200::1", "2400:3200:baba::1"],
        ),
        ("cloudflare-dns.com", &["104.16.248.249", "104.16.249.249"]),
        ("one.one.one.one", &["1.1.1.1", "1.0.0.1"]),
        ("dns.google", &["8.8.8.8", "8.8.4.4"]),
        ("dns.quad9.net", &["9.9.9.9", "149.112.112.112"]),
    ];
    for (k, ips) in builtins {
        m.insert(k.to_string(), ips.iter().map(|s| s.to_string()).collect());
    }
    let c = cfg.get("client");
    for key in ["bootstrap_dns", "direct_dns", "remote_dns"] {
        let url = c.and_then(|c| c.get(key)).and_then(|v| v.as_str()).unwrap_or("");
        if url.is_empty() {
            continue;
        }
        let parts = parse_url_parts(url);
        if let Some(h) = parts.host {
            if is_ip(&h) {
                m.entry(h.clone()).or_insert_with(|| vec![h]);
            }
        }
    }
    let tun = c.and_then(|c| c.get("tun"));
    let tun_on = tun.map(|t| truthy(t.get("enabled"))).unwrap_or(false);
    let block_v6 = tun
        .map(|t| truthy_default(t.get("block_ipv6"), true))
        .unwrap_or(false);
    if tun_on && block_v6 {
        let mut filtered_map = BTreeMap::new();
        for (k, v) in m {
            let filtered: Vec<String> = v.iter().filter(|ip| !is_ipv6(ip)).cloned().collect();
            let kept = if filtered.is_empty() { v } else { filtered };
            filtered_map.insert(k, kept);
        }
        m = filtered_map;
    }
    let mut obj = Map::new();
    for (k, v) in m {
        obj.insert(k, json!(v));
    }
    Value::Object(obj)
}

struct UrlParts {
    scheme: String,
    host: Option<String>,
    port: Option<u16>,
    path: String,
}

fn parse_url_parts(raw: &str) -> UrlParts {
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
        return UrlParts {
            scheme,
            host: None,
            port: None,
            path: raw.to_string(),
        };
    }
    let slash = rest.find('/');
    let query = rest.find('?');
    let auth_end = match (slash, query) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => rest.len(),
    };
    let authority = &rest[..auth_end];
    let path = match slash {
        Some(s) if query.map(|q| s < q).unwrap_or(true) => {
            &rest[s..query.unwrap_or(rest.len())]
        }
        _ => "",
    };
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if let Some(stripped) = hostport.strip_prefix('[') {
        if let Some(end) = stripped.find(']') {
            let h = &stripped[..end];
            let after = &stripped[end + 1..];
            let p = after.strip_prefix(':').and_then(|x| x.parse::<u16>().ok());
            (Some(h.to_ascii_lowercase()), p)
        } else {
            (Some(hostport.to_ascii_lowercase()), None)
        }
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        if !p.is_empty()
            && p.chars().all(|c| c.is_ascii_digit())
            && !h.contains(':')
        {
            (Some(h.to_ascii_lowercase()), p.parse::<u16>().ok())
        } else {
            (Some(hostport.to_ascii_lowercase()), None)
        }
    } else if !hostport.is_empty() {
        (Some(hostport.to_ascii_lowercase()), None)
    } else {
        (None, None)
    };
    UrlParts {
        scheme,
        host,
        port,
        path: path.to_string(),
    }
}

/// 从 DNS URL 生成 sing-box DNS server 配置。
pub fn dns_server_from_url(
    url: &str,
    tag: &str,
    domain_resolver: &str,
    detour: Option<&str>,
) -> Result<Value> {
    let u = parse_url_parts(url);
    let mut s = Map::new();
    match u.scheme.as_str() {
        "https" | "h3" | "quic" => {
            s.insert(
                "type".into(),
                json!(if u.scheme == "h3" { "h3" } else { "https" }),
            );
            s.insert("tag".into(), json!(tag));
            s.insert(
                "server".into(),
                match &u.host {
                    Some(h) => json!(h),
                    None => Value::Null,
                },
            );
            s.insert("domain_resolver".into(), json!(domain_resolver));
            if !u.path.is_empty() {
                s.insert("path".into(), json!(u.path));
            }
            if let Some(d) = detour.filter(|x| !x.is_empty()) {
                s.insert("detour".into(), json!(d));
            }
            return Ok(Value::Object(s));
        }
        "tls" => {
            s.insert("type".into(), json!("tls"));
            s.insert("tag".into(), json!(tag));
            s.insert(
                "server".into(),
                match &u.host {
                    Some(h) => json!(h),
                    None => Value::Null,
                },
            );
            s.insert("domain_resolver".into(), json!(domain_resolver));
            if let Some(p) = u.port {
                s.insert("server_port".into(), json!(p));
            }
            if let Some(d) = detour.filter(|x| !x.is_empty()) {
                s.insert("detour".into(), json!(d));
            }
            return Ok(Value::Object(s));
        }
        "udp" | "tcp" => {}
        _ if is_ip(url) => {}
        _ => bail!("无法识别的 DNS 地址：{url}"),
    }
    let kind = if u.scheme == "udp" || u.scheme == "tcp" {
        u.scheme.as_str()
    } else {
        "udp"
    };
    s.insert("type".into(), json!(kind));
    s.insert("tag".into(), json!(tag));
    let server = match &u.host {
        Some(h) => h.clone(),
        None => url.to_string(),
    };
    s.insert("server".into(), json!(server));
    if let Some(p) = u.port {
        s.insert("server_port".into(), json!(p));
    }
    if let Some(d) = detour.filter(|x| !x.is_empty()) {
        s.insert("detour".into(), json!(d));
    }
    Ok(Value::Object(s))
}

fn has_tag(rs: &[String], tag: &str) -> bool {
    rs.iter().any(|t| t == tag)
}

/// 渲染 DNS 段（servers + rules）。
pub fn render_dns(paths: &Paths, cfg: &Value, nodes: &[&Value]) -> Result<Value> {
    let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));
    let bootstrap = c.get("bootstrap_dns").and_then(|v| v.as_str()).unwrap_or("");
    let remote = c.get("remote_dns").and_then(|v| v.as_str()).unwrap_or("");
    let direct = c.get("direct_dns").and_then(|v| v.as_str()).unwrap_or("");
    let servers = vec![
        dns_server_from_url(bootstrap, "bootstrap", "hosts", None)?,
        dns_server_from_url(remote, "remote", "hosts", Some("proxy"))?,
        dns_server_from_url(direct, "direct", "hosts", None)?,
        json!({"type": "hosts", "tag": "hosts", "predefined": hosts_entries(cfg)}),
    ];
    let rs: Vec<String> = rule_set_defs(paths, cfg)
        .iter()
        .filter_map(|d| d.get("tag").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    let mut rules: Vec<Value> = Vec::new();
    let tun = c.get("tun").cloned().unwrap_or_else(|| json!({}));
    let tun_on = truthy(tun.get("enabled"));
    let block_v6 = truthy_default(tun.get("block_ipv6"), true);
    if tun_on && block_v6 {
        rules.push(json!({
            "action": "predefined", "rcode": "NOERROR", "query_type": [28]
        }));
    }
    let mut node_domains: BTreeSet<String> = BTreeSet::new();
    for n in nodes {
        if let Some(s) = n.get("server").and_then(|v| v.as_str()) {
            if !is_ip(s) {
                node_domains.insert(s.to_string());
            }
        }
    }
    if !node_domains.is_empty() {
        let ds: Vec<String> = node_domains.into_iter().collect();
        rules.push(json!({"server": "bootstrap", "domain": ds}));
    }
    rules.push(json!({"server": "hosts", "ip_accept_any": true}));
    rules.push(json!({
        "action": "predefined", "rcode": "NOTIMP", "query_type": [64, 65]
    }));
    rules.push(json!({"clash_mode": "Direct", "server": "direct"}));
    rules.push(json!({"clash_mode": "Global", "server": "remote"}));
    if has_tag(&rs, RS_PROXY) {
        rules.push(json!({"server": "remote", "rule_set": [RS_PROXY]}));
    } else {
        for d in raw_vec(c.get("proxy_domains")) {
            let d = value_to_string(&d);
            rules.push(json!({
                "server": "remote",
                "domain": [d],
                "domain_suffix": [format!(".{d}")],
            }));
        }
    }
    if has_tag(&rs, RS_DIRECT) {
        rules.push(json!({"server": "direct", "rule_set": [RS_DIRECT]}));
    } else {
        for d in raw_vec(c.get("direct_domains")) {
            let d = value_to_string(&d);
            rules.push(json!({
                "server": "direct",
                "domain": [d],
                "domain_suffix": [format!(".{d}")],
            }));
        }
    }
    if truthy_default(c.get("ai_group"), true) {
        if has_tag(&rs, RS_AI) {
            rules.push(json!({"server": "remote", "rule_set": [RS_AI]}));
        } else if truthy(c.get("ai_domains")) {
            let ds = domains_of(cfg, "ai_domains");
            if !ds.is_empty() {
                let suffix: Vec<String> = ds.iter().map(|d| format!(".{d}")).collect();
                rules.push(json!({
                    "server": "remote",
                    "domain": ds,
                    "domain_suffix": suffix,
                }));
            }
        }
    }
    if has_tag(&rs, "geosite-category-ads-all") {
        rules.push(json!({
            "action": "predefined",
            "rcode": "NXDOMAIN",
            "rule_set": ["geosite-category-ads-all"],
        }));
    }
    if has_tag(&rs, "geosite-private") {
        rules.push(json!({"server": "direct", "rule_set": ["geosite-private"]}));
    }
    if has_tag(&rs, "geosite-gfw") {
        rules.push(json!({"server": "remote", "rule_set": ["geosite-gfw"]}));
    }
    if truthy(c.get("cn_direct")) && truthy_default(c.get("apple_cn_direct"), true) {
        let exclusions: Vec<&str> = APPLE_PROXY_EXCLUSIONS.to_vec();
        let excl_suffix: Vec<String> = exclusions.iter().map(|d| format!(".{d}")).collect();
        rules.push(json!({
            "server": "remote",
            "domain": exclusions,
            "domain_suffix": excl_suffix,
        }));
        let apple: Vec<&str> = APPLE_CN_DIRECT_DOMAINS.to_vec();
        let apple_suffix: Vec<String> = apple.iter().map(|d| format!(".{d}")).collect();
        rules.push(json!({
            "server": "direct",
            "domain": apple,
            "domain_suffix": apple_suffix,
        }));
    }
    if has_tag(&rs, "geosite-cn") {
        rules.push(json!({"server": "direct", "rule_set": ["geosite-cn"]}));
    }
    let mut dns = Map::new();
    dns.insert("servers".into(), Value::Array(servers));
    dns.insert("rules".into(), Value::Array(rules));
    dns.insert("final".into(), json!("remote"));
    dns.insert("independent_cache".into(), json!(true));
    if tun_on && block_v6 {
        dns.insert("strategy".into(), json!("prefer_ipv4"));
    }
    Ok(Value::Object(dns))
}

/// route/dns 引用的规则集定义列表。
pub fn rule_set_defs(paths: &Paths, cfg: &Value) -> Vec<Value> {
    let c = cfg.get("client");
    let have = paths.assets_srss_dir();
    let mut want: Vec<&str> = if c.map(|c| truthy(c.get("cn_direct"))).unwrap_or(false) {
        vec!["geosite-private", "geosite-gfw", "geosite-cn", "geoip-cn"]
    } else {
        vec!["geosite-private"]
    };
    if c.map(|c| truthy_default(c.get("ad_block"), true))
        .unwrap_or(true)
    {
        want.push("geosite-category-ads-all");
    }
    let mut defs = Vec::new();
    for tag in want {
        let p = have.join(format!("{tag}.srs"));
        if p.exists() {
            defs.push(json!({
                "tag": tag,
                "type": "local",
                "format": "binary",
                "path": p.to_string_lossy(),
            }));
        }
    }
    if dynamic_rule_sets(paths, cfg) {
        let mut dyn_tags: Vec<&str> = vec![RS_PROXY, RS_DIRECT];
        if c.map(|c| truthy_default(c.get("ai_group"), true))
            .unwrap_or(true)
        {
            dyn_tags.push(RS_AI);
        }
        dyn_tags.extend([RS_PROXY_PROC, RS_DIRECT_PROC]);
        for tag in dyn_tags {
            defs.push(json!({
                "tag": tag,
                "type": "local",
                "format": "source",
                "path": ruleset_path(paths, tag).to_string_lossy(),
            }));
        }
    }
    defs
}

/// 提取节点服务器 IP (CIDR) 与域名，用于路由层直连防套娃。
pub fn node_server_bypass(nodes: &[&Value]) -> (Vec<String>, Vec<String>) {
    let mut ips = BTreeSet::new();
    let mut doms = BTreeSet::new();
    for n in nodes {
        let s = n
            .get("server")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if s.is_empty() {
            continue;
        }
        if is_ip(s) {
            if is_ipv6(s) {
                ips.insert(format!("{s}/128"));
            } else {
                ips.insert(format!("{s}/32"));
            }
        } else {
            let d = norm_domain(s);
            if !d.is_empty() {
                doms.insert(d);
            }
        }
    }
    (ips.into_iter().collect(), doms.into_iter().collect())
}

fn domain_rule(domains: &[&str]) -> (Vec<Value>, Vec<String>) {
    let domain: Vec<Value> = domains.iter().map(|d| json!(d)).collect();
    let suffix: Vec<String> = domains.iter().map(|d| format!(".{d}")).collect();
    (domain, suffix)
}

/// 构造 route.rules。顺序即优先级，explain 复用同一份。
pub fn build_rules(
    cfg: &Value,
    tun_on: bool,
    rs: &[String],
    nodes: Option<&[Value]>,
) -> Vec<Value> {
    let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));
    let cfg_nodes = cfg
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let node_slice = nodes.unwrap_or(cfg_nodes);
    let node_refs: Vec<&Value> = node_slice.iter().collect();
    let (node_ips, node_doms) = node_server_bypass(&node_refs);
    let mut rules: Vec<Value> = Vec::new();
    rules.push(json!({"action": "sniff"}));
    rules.push(json!({
        "network": ["udp"], "port": [5353, 5355], "outbound": "direct"
    }));
    rules.push(json!({
        "protocol": ["dns"], "port": [53], "action": "hijack-dns"
    }));
    rules.push(json!({"outbound": "direct", "ip_is_private": true}));
    if has_tag(rs, "geosite-private") {
        rules.push(json!({"outbound": "direct", "rule_set": ["geosite-private"]}));
    }
    if !node_ips.is_empty() {
        rules.push(json!({"outbound": "direct", "ip_cidr": node_ips}));
    }
    if !node_doms.is_empty() {
        rules.push(json!({"outbound": "direct", "domain": node_doms}));
    }
    if tun_on {
        rules.push(json!({
            "ip_cidr": ["224.0.0.0/4", "ff00::/8"], "outbound": "direct"
        }));
    }
    rules.push(json!({
        "outbound": "direct",
        "ip_cidr": [
            "223.5.5.5", "223.6.6.6", "119.29.29.29", "1.12.12.12", "120.53.53.53",
            "180.76.76.76", "114.114.114.114", "114.114.115.115"
        ]
    }));
    rules.push(json!({
        "outbound": "direct",
        "domain": ["alidns.com", "doh.pub", "dot.pub", "360.cn", "onedns.net"],
        "domain_suffix": [".alidns.com", ".doh.pub", ".dot.pub", ".360.cn", ".onedns.net"]
    }));
    rules.push(json!({"outbound": "direct", "clash_mode": "Direct"}));
    rules.push(json!({"protocol": ["stun"], "action": "reject"}));
    if tun_on && truthy_default(c.get("tun").and_then(|t| t.get("block_ipv6")), true) {
        rules.push(json!({"ip_version": 6, "action": "reject"}));
    }
    rules.push(json!({"outbound": "proxy", "clash_mode": "Global"}));
    if has_tag(rs, RS_PROXY_PROC) {
        rules.push(json!({"outbound": "proxy", "rule_set": [RS_PROXY_PROC]}));
    } else if truthy(c.get("proxy_processes")) {
        let ps = processes_of(cfg, "proxy_processes");
        if !ps.is_empty() {
            rules.push(json!({"outbound": "proxy", "process_name": ps}));
        }
    }
    if has_tag(rs, RS_DIRECT_PROC) {
        rules.push(json!({"outbound": "direct", "rule_set": [RS_DIRECT_PROC]}));
    } else if truthy(c.get("direct_processes")) {
        let ps = processes_of(cfg, "direct_processes");
        if !ps.is_empty() {
            rules.push(json!({"outbound": "direct", "process_name": ps}));
        }
    }
    if has_tag(rs, RS_PROXY) {
        rules.push(json!({"outbound": "proxy", "rule_set": [RS_PROXY]}));
    } else if truthy(c.get("proxy_domains")) {
        let raw = raw_vec(c.get("proxy_domains"));
        let suffix: Vec<String> = raw
            .iter()
            .map(|d| format!(".{}", value_to_string(d)))
            .collect();
        rules.push(json!({
            "outbound": "proxy",
            "domain": raw,
            "domain_suffix": suffix,
        }));
    }
    if has_tag(rs, RS_DIRECT) {
        rules.push(json!({"outbound": "direct", "rule_set": [RS_DIRECT]}));
    } else if truthy(c.get("direct_domains")) {
        let raw = raw_vec(c.get("direct_domains"));
        let suffix: Vec<String> = raw
            .iter()
            .map(|d| format!(".{}", value_to_string(d)))
            .collect();
        rules.push(json!({
            "outbound": "direct",
            "domain": raw,
            "domain_suffix": suffix,
        }));
    }
    if truthy_default(c.get("ai_group"), true) {
        if has_tag(rs, RS_AI) {
            rules.push(json!({"outbound": "ai", "rule_set": [RS_AI]}));
        } else if truthy(c.get("ai_domains")) {
            let ds = domains_of(cfg, "ai_domains");
            if !ds.is_empty() {
                let suffix: Vec<String> = ds.iter().map(|d| format!(".{d}")).collect();
                rules.push(json!({
                    "outbound": "ai",
                    "domain": ds,
                    "domain_suffix": suffix,
                }));
            }
        }
    }
    if has_tag(rs, "geosite-category-ads-all") {
        rules.push(json!({
            "action": "reject", "rule_set": ["geosite-category-ads-all"]
        }));
    }
    if truthy(c.get("block_quic")) {
        rules.push(json!({
            "network": ["udp"], "port": [443], "action": "reject"
        }));
    }
    if has_tag(rs, "geosite-gfw") {
        rules.push(json!({"outbound": "proxy", "rule_set": ["geosite-gfw"]}));
    }
    if truthy(c.get("cn_direct")) && truthy_default(c.get("apple_cn_direct"), true) {
        let (excl_dom, excl_suf) = domain_rule(APPLE_PROXY_EXCLUSIONS);
        rules.push(json!({
            "outbound": "proxy",
            "domain": excl_dom,
            "domain_suffix": excl_suf,
        }));
        let (apple_dom, apple_suf) = domain_rule(APPLE_CN_DIRECT_DOMAINS);
        rules.push(json!({
            "outbound": "direct",
            "domain": apple_dom,
            "domain_suffix": apple_suf,
        }));
    }
    if has_tag(rs, "geosite-cn") {
        rules.push(json!({"outbound": "direct", "rule_set": ["geosite-cn"]}));
    }
    if has_tag(rs, "geoip-cn") {
        rules.push(json!({"inbound": ["mixed"], "action": "resolve"}));
        rules.push(json!({"outbound": "direct", "rule_set": ["geoip-cn"]}));
    }
    rules
}

/// 渲染完整 sing-box 配置。
pub fn render_config(paths: &Paths, cfg: &Value) -> Result<Value> {
    let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));
    let nodes = enabled_nodes(cfg);
    let all_nodes = cfg
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    if all_nodes.is_empty() {
        bail!("nodes.json 里没有节点，先跑 umbra import 或手工添加");
    }
    if nodes.is_empty() {
        bail!("所有节点都被停用了（umbra enable <name>）");
    }
    for n in &nodes {
        let p = validate_node(n);
        if !p.is_empty() {
            let name = n
                .get("name")
                .map(value_to_string)
                .unwrap_or_else(|| "None".to_string());
            bail!("节点 {name} 配置不完整：{}", p.join("、"));
        }
    }
    let tags: Vec<String> = nodes
        .iter()
        .filter_map(|n| n.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    let primary_tags: Vec<String> = nodes
        .iter()
        .filter(|n| !truthy(n.get("backup")))
        .filter_map(|n| n.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    let auto_tags = if primary_tags.len() >= 2 {
        primary_tags
    } else {
        tags.clone()
    };
    let has_auto = truthy_default(c.get("auto_group"), true) && auto_tags.len() >= 2;
    let mut proxy_choices: Vec<String> = Vec::new();
    if has_auto {
        proxy_choices.push("auto".to_string());
    }
    proxy_choices.extend(tags.iter().cloned());
    let ov = crate::config::overrides(paths);
    let wanted_active = ov
        .get("active")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            cfg.get("active")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
        .to_string();
    let proxy_default = if wanted_active == "auto" && has_auto {
        "auto".to_string()
    } else {
        let active_name = active_node(paths, cfg)
            .and_then(|n| n.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if tags.iter().any(|t| t == active_name) {
            active_name.to_string()
        } else {
            tags.first().cloned().unwrap_or_default()
        }
    };
    let mut outbounds: Vec<Value> = Vec::new();
    outbounds.push(json!({
        "type": "selector",
        "tag": "proxy",
        "outbounds": proxy_choices,
        "default": proxy_default,
        "interrupt_exist_connections": false,
    }));
    if has_auto {
        outbounds.push(json!({
            "type": "urltest",
            "tag": "auto",
            "outbounds": auto_tags,
            "url": "https://www.gstatic.com/generate_204",
            "interval": "5m",
            "tolerance": 50,
        }));
    }
    if truthy_default(c.get("ai_group"), true) {
        let mut ai_choices: Vec<String> = vec!["proxy".to_string()];
        if has_auto {
            ai_choices.push("auto".to_string());
        }
        ai_choices.extend(tags.iter().cloned());
        let mut ai_def = c
            .get("ai_node")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if ai_def.is_empty() {
            ai_def = "proxy".to_string();
        }
        if !ai_choices.iter().any(|x| x == &ai_def) {
            ai_def = "proxy".to_string();
        }
        outbounds.push(json!({
            "type": "selector",
            "tag": "ai",
            "outbounds": ai_choices,
            "default": ai_def,
            "interrupt_exist_connections": false,
        }));
    }
    for n in &nodes {
        outbounds.push(render_outbound(n)?);
    }
    outbounds.push(json!({"type": "direct", "tag": "direct"}));

    let allow_lan = truthy(c.get("allow_lan"));
    let configured_listen = c.get("listen").and_then(Value::as_str).unwrap_or("").trim();
    let listen_is_loopback = configured_listen == "localhost"
        || configured_listen == "::1"
        || configured_listen == "[::1]"
        || configured_listen.starts_with("127.");
    let listen_host = if allow_lan {
        "0.0.0.0"
    } else if listen_is_loopback {
        configured_listen
    } else {
        "127.0.0.1"
    };
    let mut inbounds = vec![json!({
        "type": "mixed",
        "tag": "mixed",
        "listen": listen_host,
        "listen_port": eff_port(paths, cfg),
    })];
    let tun_on = truthy(c.get("tun").and_then(|t| t.get("enabled")));
    if tun_on {
        inbounds.push(json!({
            "type": "tun",
            "tag": "tun",
            "interface_name": tun_iface(),
            "address": ["172.19.0.1/30"],
            "auto_route": true,
            "strict_route": true,
            "stack": "mixed",
            "mtu": 9000,
        }));
    }
    let rs_defs = rule_set_defs(paths, cfg);
    let rs_tags: Vec<String> = rs_defs
        .iter()
        .filter_map(|d| d.get("tag").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    let rules = build_rules(cfg, tun_on, &rs_tags, Some(all_nodes));
    let mut route = Map::new();
    route.insert(
        "default_domain_resolver".into(),
        json!({"server": "direct"}),
    );
    route.insert("final".into(), json!("proxy"));
    route.insert("rule_set".into(), Value::Array(rs_defs));
    route.insert("rules".into(), Value::Array(rules));
    if tun_on {
        route.insert("auto_detect_interface".into(), json!(true));
    }
    let log_level = c
        .get("log_level")
        .and_then(|v| v.as_str())
        .unwrap_or("warn");
    let conf = json!({
        "log": {"level": log_level, "timestamp": true},
        "dns": render_dns(paths, cfg, &nodes)?,
        "inbounds": inbounds,
        "outbounds": outbounds,
        "route": Value::Object(route),
        "experimental": {
            "cache_file": {
                "enabled": true,
                "path": paths.runtime_dir().join("cache.db").to_string_lossy(),
            },
            "clash_api": {
                "external_controller": format!("127.0.0.1:{}", eff_api_port(paths, cfg)),
                "secret": api_secret(paths, true)?,
            },
        },
    });
    Ok(conf)
}

/// 落盘规则集并写入 `runtime/config.json`（0600）。
pub fn write_config(paths: &Paths, cfg: &Value) -> Result<PathBuf> {
    write_rule_files(paths, cfg, false)?;
    let path = paths.config_json();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conf = render_config(paths, cfg)?;
    crate::io_utils::secure_write(&path, pretty_json(&conf).as_bytes())?;
    Ok(path)
}

/// 内部辅助：判断路径是否存在（供测试/调用方复用）。
pub fn rule_file_exists(path: &Path) -> bool {
    path.exists()
}
