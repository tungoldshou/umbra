//! 域名/进程名单归一化、名单变更、以及 explain 的 DNS + 路由双层判定。

use crate::config::{
    active_node, enabled_nodes, is_ip, value_to_string,
};
use crate::io_utils::run_cmd;
use crate::paths::Paths;
use crate::render::{
    build_rules, render_dns, rule_set_defs, ruleset_path, DYNAMIC_PROCESS_RS,
};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

static SCHEME_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[a-z][a-z0-9+.-]*://").expect("valid scheme regex"));
static DOMAIN_PORT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(.+):(\d{1,5})$").expect("valid domain port regex"));
static DOMAIN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?$").expect("valid domain regex"));

/// 统一成裸域名：去 scheme、路径、端口、前导点，小写；非法域名返回空串。
pub fn norm_domain(d: &str) -> String {
    let mut s = d.trim().to_lowercase();
    if s.is_empty() || s.contains('*') {
        return String::new();
    }
    if s.chars()
        .any(|ch| ch.is_whitespace() || (ch as u32) < 32 || ch as u32 == 127)
    {
        return String::new();
    }
    s = SCHEME_RE.replace(&s, "").to_string();
    if let Some(idx) = s.find('/') {
        s.truncate(idx);
    }
    if let Some(idx) = s.find('?') {
        s.truncate(idx);
    }
    if let Some(idx) = s.rfind('@') {
        s = s[idx + 1..].to_string();
    }
    if s.contains(':') {
        match DOMAIN_PORT_RE.captures(&s) {
            Some(caps) => {
                s = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
            }
            None => return String::new(),
        }
    }
    let s = s.trim_matches('.').to_string();
    if s.is_empty() || s.chars().count() > 253 {
        return String::new();
    }
    if s.contains("..") || !DOMAIN_RE.is_match(&s) {
        return String::new();
    }
    s
}

/// 统一成进程可执行文件名（如 WeChat / Cursor / git）；非法输入返回空串。
pub fn norm_process(p: &str) -> String {
    let mut s = p.trim().to_string();
    if s.is_empty()
        || s.chars()
            .any(|ch| (ch as u32) < 32 || ch as u32 == 127)
    {
        return String::new();
    }
    if s.contains('/') || s.contains('\\') {
        s = s
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
    }
    if s.is_empty() || s.chars().count() > 128 {
        return String::new();
    }
    s
}

fn client_string_list(cfg: &Value, key: &str) -> Vec<String> {
    cfg.get("client")
        .and_then(|c| c.get(key))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn set_client_list(cfg: &mut Value, key: &str, list: &[String]) {
    if let Some(client) = cfg.get_mut("client").and_then(|c| c.as_object_mut()) {
        client.insert(key.to_string(), json!(list));
    }
}

/// 把域名写进 proxy_domains / direct_domains / ai_domains，并保证三处互斥。
pub fn apply_domain_change(
    cfg: &mut Value,
    domains: &[String],
    to_proxy: bool,
    target_key: Option<&str>,
) -> Vec<String> {
    let proxy = client_string_list(cfg, "proxy_domains");
    let direct = client_string_list(cfg, "direct_domains");
    let ai = client_string_list(cfg, "ai_domains");
    let dest = target_key.unwrap_or(if to_proxy {
        "proxy_domains"
    } else {
        "direct_domains"
    });
    let mut lists: Vec<(String, Vec<String>)> = vec![
        ("proxy_domains".to_string(), proxy),
        ("direct_domains".to_string(), direct),
        ("ai_domains".to_string(), ai),
    ];
    let mut changed: Vec<String> = Vec::new();
    for d in domains {
        if let Some((_, lst)) = lists.iter_mut().find(|(k, _)| k == dest) {
            if !lst.contains(d) {
                lst.push(d.clone());
                changed.push(d.clone());
            }
        }
        for (k, lst) in lists.iter_mut() {
            if k != dest {
                if let Some(pos) = lst.iter().position(|x| x == d) {
                    lst.remove(pos);
                    if !changed.contains(d) {
                        changed.push(d.clone());
                    }
                }
            }
        }
    }
    let proxy = lists
        .iter()
        .find(|(k, _)| k == "proxy_domains")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let direct = lists
        .iter()
        .find(|(k, _)| k == "direct_domains")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let ai = lists
        .iter()
        .find(|(k, _)| k == "ai_domains")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    set_client_list(cfg, "proxy_domains", &proxy);
    set_client_list(cfg, "direct_domains", &direct);
    set_client_list(cfg, "ai_domains", &ai);
    changed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessAction {
    Allow,
    Deny,
    Remove,
    Clear,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessChange {
    pub changed: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
    pub names: Vec<String>,
}

/// 管理按进程分流名单（proxy_processes / direct_processes）。
pub fn apply_process_change(
    cfg: &mut Value,
    raw_names: &[String],
    action: ProcessAction,
    kind: Option<&str>,
) -> ProcessChange {
    let names: Vec<String> = raw_names
        .iter()
        .map(|x| norm_process(x))
        .filter(|p| !p.is_empty())
        .collect();
    let mut proxy = client_string_list(cfg, "proxy_processes");
    let mut direct = client_string_list(cfg, "direct_processes");
    let mut out = ProcessChange {
        names: names.clone(),
        ..Default::default()
    };
    match action {
        ProcessAction::Allow | ProcessAction::Deny => {
            let allow = action == ProcessAction::Allow;
            for p in &names {
                if allow {
                    if !proxy.contains(p) {
                        proxy.push(p.clone());
                        out.changed.push(p.clone());
                    }
                    if let Some(pos) = direct.iter().position(|x| x == p) {
                        direct.remove(pos);
                    }
                } else {
                    if !direct.contains(p) {
                        direct.push(p.clone());
                        out.changed.push(p.clone());
                    }
                    if let Some(pos) = proxy.iter().position(|x| x == p) {
                        proxy.remove(pos);
                    }
                }
            }
            set_client_list(cfg, "proxy_processes", &proxy);
            set_client_list(cfg, "direct_processes", &direct);
            out.unchanged = names
                .iter()
                .filter(|p| !out.changed.contains(p))
                .cloned()
                .collect();
        }
        ProcessAction::Remove => {
            for key in ["proxy_processes", "direct_processes"] {
                let old = client_string_list(cfg, key);
                let mut keep = Vec::new();
                for x in old {
                    if names.contains(&x) {
                        out.removed.push(x);
                    } else {
                        keep.push(x);
                    }
                }
                set_client_list(cfg, key, &keep);
            }
        }
        ProcessAction::Clear => {
            let keys: Vec<&str> = match kind {
                Some("proxy") => vec!["proxy_processes"],
                Some("direct") => vec!["direct_processes"],
                _ => vec!["proxy_processes", "direct_processes"],
            };
            for key in keys {
                let old = client_string_list(cfg, key);
                out.removed.extend(old);
                set_client_list(cfg, key, &[]);
            }
        }
    }
    out
}

/// 用 sing-box rule-set match 判断域名是否命中某规则集。
/// 找不到规则集文件返回 None（未知），不当作不命中。
pub fn match_rule_set(
    paths: &Paths,
    cfg: &Value,
    tag: &str,
    domain: &str,
    cache: &mut HashMap<(String, String), Option<bool>>,
) -> Option<bool> {
    let key = (
        tag.to_string(),
        domain.to_lowercase().trim_end_matches('.').to_string(),
    );
    if let Some(v) = cache.get(&key) {
        return *v;
    }
    let candidates = [
        (paths.assets_srss_dir().join(format!("{tag}.srs")), "binary"),
        (ruleset_path(paths, tag), "source"),
    ];
    for (path, fmt) in candidates {
        if !path.exists() {
            continue;
        }
        let core = crate::config::core_path(paths, cfg);
        let cmd: Vec<String> = vec![
            core.to_string_lossy().to_string(),
            "rule-set".to_string(),
            "match".to_string(),
            "-f".to_string(),
            fmt.to_string(),
            path.to_string_lossy().to_string(),
            domain.to_string(),
        ];
        let (rc, out) = run_cmd(&cmd, 15);
        let hit = rc == 0 && out.contains("match rules.");
        cache.insert(key, Some(hit));
        return Some(hit);
    }
    cache.insert(key, None);
    None
}

/// domain / domain_suffix / domain_keyword / domain_regex 四类匹配。
pub fn domain_hit(rule: &Value, domain: &str) -> String {
    let dom = domain.to_lowercase();
    let dom = dom.trim_end_matches('.');
    if let Some(arr) = rule.get("domain").and_then(|v| v.as_array()) {
        for d in arr {
            if let Some(ds) = d.as_str() {
                if dom == ds.to_lowercase().trim_end_matches('.') {
                    return format!("domain={ds}");
                }
            }
        }
    }
    if let Some(arr) = rule.get("domain_suffix").and_then(|v| v.as_array()) {
        for d in arr {
            if let Some(ds) = d.as_str() {
                let s = ds.to_lowercase();
                let s = s.trim_end_matches('.');
                let suffix = if s.starts_with('.') {
                    s.to_string()
                } else {
                    format!(".{s}")
                };
                if dom == s.trim_start_matches('.') || dom.ends_with(&suffix) {
                    return format!("domain_suffix={ds}");
                }
            }
        }
    }
    if let Some(arr) = rule.get("domain_keyword").and_then(|v| v.as_array()) {
        for d in arr {
            if let Some(ds) = d.as_str() {
                if dom.contains(&ds.to_lowercase()) {
                    return format!("domain_keyword={ds}");
                }
            }
        }
    }
    if let Some(arr) = rule.get("domain_regex").and_then(|v| v.as_array()) {
        for d in arr {
            if let Some(ds) = d.as_str() {
                if let Ok(re) = Regex::new(ds) {
                    if re.is_match(dom) {
                        return format!("domain_regex={ds}");
                    }
                }
            }
        }
    }
    String::new()
}

fn parse_cidr(s: &str) -> Option<(IpAddr, u8)> {
    let s = s.trim();
    let (ip, p): (IpAddr, u8) = match s.split_once('/') {
        Some((addr, prefix)) => (addr.trim().parse().ok()?, prefix.trim().parse().ok()?),
        // 对齐 Python ip_network(..., strict=False)：裸 IP 视为 /32 或 /128。
        None => {
            let ip: IpAddr = s.parse().ok()?;
            let p = if ip.is_ipv4() { 32 } else { 128 };
            (ip, p)
        }
    };
    let max = if ip.is_ipv4() { 32 } else { 128 };
    if p > max {
        return None;
    }
    Some((ip, p))
}

fn cidr_contains(net: IpAddr, prefix: u8, ip: IpAddr) -> bool {
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(a)) => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix as u32)
            };
            (u32::from(n) & mask) == (u32::from(a) & mask)
        }
        (IpAddr::V6(n), IpAddr::V6(a)) => {
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix as u32)
            };
            (u128::from(n) & mask) == (u128::from(a) & mask)
        }
        _ => false,
    }
}

fn ip_is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || in_cidr_v4(v4, [100, 64, 0, 0], 10)
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || (seg[0] & 0xfe00) == 0xfc00
                || (seg[0] & 0xffc0) == 0xfe80
        }
    }
}

fn in_cidr_v4(v4: Ipv4Addr, net: [u8; 4], prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix as u32)
    };
    (u32::from(v4) & mask) == (u32::from(Ipv4Addr::from(net)) & mask)
}

/// 匹配 ip_is_private / ip_cidr / geoip rule_set。
pub fn ip_hit<F>(rule: &Value, ips: &[String], matcher: &F) -> String
where
    F: Fn(&str, &str) -> Option<bool>,
{
    if ips.is_empty() {
        return String::new();
    }
    if crate::config::truthy(rule.get("ip_is_private")) {
        for ip_s in ips {
            if let Ok(ip) = ip_s.parse::<IpAddr>() {
                if ip_is_private(ip) {
                    return format!("ip_is_private({ip_s})");
                }
            }
        }
    }
    if let Some(arr) = rule.get("ip_cidr").and_then(|v| v.as_array()) {
        for cidr in arr {
            if let Some(cidr_s) = cidr.as_str() {
                if let Some((net, prefix)) = parse_cidr(cidr_s) {
                    for ip_s in ips {
                        if let Ok(ip) = ip_s.parse::<IpAddr>() {
                            if cidr_contains(net, prefix, ip) {
                                return format!("ip_cidr={cidr_s} ({ip_s})");
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(arr) = rule.get("rule_set").and_then(|v| v.as_array()) {
        for tag in arr {
            if let Some(tag_s) = tag.as_str() {
                if !tag_s.starts_with("geoip-") {
                    continue;
                }
                for ip_s in ips {
                    if matcher(tag_s, ip_s) == Some(true) {
                        return format!("rule_set={tag_s} ({ip_s})");
                    }
                }
            }
        }
    }
    String::new()
}

/// 尝试快速解析域名得到 IP 列表（供 explain 判断 geoip-cn / private IP）。
pub fn resolve_ips_quick(domain: &str, _timeout: f64) -> Vec<String> {
    if is_ip(domain) {
        return vec![domain.to_string()];
    }
    use std::net::ToSocketAddrs;
    let addrs = match (domain, 0u16).to_socket_addrs() {
        Ok(a) => a,
        Err(_) => return Vec::new(),
    };
    let mut ips: Vec<String> = Vec::new();
    for addr in addrs {
        let ip = addr.ip().to_string();
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    ips.truncate(4);
    ips
}

fn explain_dns<F>(
    paths: &Paths,
    cfg: &Value,
    domain: &str,
    matcher: &F,
) -> (String, String)
where
    F: Fn(&str, &str) -> Option<bool>,
{
    let nodes = enabled_nodes(cfg);
    let dns_conf = match render_dns(paths, cfg, &nodes) {
        Ok(v) => v,
        Err(_) => return ("remote".to_string(), "final".to_string()),
    };
    let final_server = dns_conf
        .get("final")
        .and_then(|v| v.as_str())
        .unwrap_or("remote")
        .to_string();
    if let Some(rules) = dns_conf.get("rules").and_then(|v| v.as_array()) {
        for r in rules {
            if crate::config::truthy(r.get("query_type"))
                || crate::config::truthy(r.get("clash_mode"))
                || crate::config::truthy(r.get("ip_accept_any"))
            {
                continue;
            }
            let mut why = domain_hit(r, domain);
            if why.is_empty() {
                if let Some(arr) = r.get("rule_set").and_then(|v| v.as_array()) {
                    for tag in arr {
                        if let Some(tag_s) = tag.as_str() {
                            if matcher(tag_s, domain) == Some(true) {
                                why = format!("rule_set={tag_s}");
                                break;
                            }
                        }
                    }
                }
            }
            if why.is_empty() {
                continue;
            }
            if r.get("action").and_then(|v| v.as_str()) == Some("predefined") {
                let rcode = r
                    .get("rcode")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("predefined")
                    .to_string();
                return (rcode, why);
            }
            let server = r
                .get("server")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| final_server.clone());
            return (server, why);
        }
    }
    (final_server, "final".to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExplainEntry {
    pub domain: String,
    pub matched: bool,
    pub rule_index: Option<usize>,
    pub reason: String,
    pub action: String,
    pub outbound: String,
    pub exit: String,
    pub verdict: String,
    pub dns_server: String,
    pub dns_reason: String,
    pub resolved_ips: Vec<String>,
    pub geoip_hit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExplainOutput {
    pub ok: bool,
    pub exit: String,
    pub results: Vec<ExplainEntry>,
}

fn exit_description(paths: &Paths, cfg: &Value) -> String {
    match active_node(paths, cfg) {
        Some(cur) => {
            let name = cur.get("name").map(value_to_string).unwrap_or_default();
            let typ = cur.get("type").map(value_to_string).unwrap_or_default();
            let server = cur.get("server").map(value_to_string).unwrap_or_default();
            let port = cur.get("port").map(value_to_string).unwrap_or_default();
            format!("{name} ({typ} {server}:{port})")
        }
        None => "proxy".to_string(),
    }
}

/// 解释域名/URL 会命中哪条 DNS 规则与路由规则、走哪个出口。
pub fn explain_domain_with<F, R>(
    paths: &Paths,
    cfg: &Value,
    raw_inputs: &[String],
    no_dns: bool,
    matcher: &F,
    resolver: &R,
) -> ExplainOutput
where
    F: Fn(&str, &str) -> Option<bool>,
    R: Fn(&str) -> Vec<String>,
{
    let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));
    let tun_on = crate::config::truthy(c.get("tun").and_then(|t| t.get("enabled")));
    let rs_defs = rule_set_defs(paths, cfg);
    let rs_tags: Vec<String> = rs_defs
        .iter()
        .filter_map(|d| d.get("tag").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    let rules = build_rules(cfg, tun_on, &rs_tags, None);
    let exit_desc = exit_description(paths, cfg);
    let ai_exit = c
        .get("ai_node")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let ai_exit = if ai_exit.is_empty() {
        "proxy".to_string()
    } else {
        ai_exit
    };
    let mut results = Vec::new();
    for raw in raw_inputs {
        let trimmed = raw.trim();
        let domain = if is_ip(trimmed) {
            trimmed.to_string()
        } else {
            let nd = norm_domain(raw);
            if !nd.is_empty() {
                nd
            } else {
                raw.trim().trim_end_matches('.').to_string()
            }
        };
        let (dns_server, dns_reason) = if is_ip(&domain) {
            ("-".to_string(), "ip".to_string())
        } else {
            explain_dns(paths, cfg, &domain, matcher)
        };
        let resolved_ips: Vec<String> = if no_dns {
            Vec::new()
        } else {
            resolver(&domain)
        };
        let mut entry = ExplainEntry {
            domain: domain.clone(),
            matched: false,
            rule_index: None,
            reason: String::new(),
            action: String::new(),
            outbound: String::new(),
            exit: exit_desc.clone(),
            verdict: String::new(),
            dns_server,
            dns_reason,
            resolved_ips: resolved_ips.clone(),
            geoip_hit: String::new(),
        };
        let mut decided = false;
        let mut geoip_hit = String::new();
        for (idx, r) in rules.iter().enumerate() {
            if crate::config::truthy(r.get("clash_mode")) {
                continue;
            }
            if let Some(act) = r.get("action").and_then(|v| v.as_str()) {
                if matches!(act, "sniff" | "hijack-dns" | "resolve") {
                    continue;
                }
            }
            let mut why = if is_ip(&domain) {
                String::new()
            } else {
                domain_hit(r, &domain)
            };
            if why.is_empty() && !is_ip(&domain) {
                if let Some(arr) = r.get("rule_set").and_then(|v| v.as_array()) {
                    for tag in arr {
                        if let Some(tag_s) = tag.as_str() {
                            if tag_s.starts_with("geoip-")
                                || DYNAMIC_PROCESS_RS.contains(&tag_s)
                            {
                                continue;
                            }
                            if matcher(tag_s, &domain) == Some(true) {
                                why = format!("rule_set={tag_s}");
                                break;
                            }
                        }
                    }
                }
            }
            if why.is_empty() && !resolved_ips.is_empty() {
                why = ip_hit(r, &resolved_ips, matcher);
                if why.contains("geoip-") {
                    geoip_hit = why.clone();
                }
            }
            if why.is_empty() {
                continue;
            }
            let act = r.get("action").and_then(|v| v.as_str());
            let ob = r.get("outbound").and_then(|v| v.as_str());
            let verdict = if act == Some("reject") {
                "拒绝（广告/多播/ipv6 拦截）".to_string()
            } else if ob == Some("ai") {
                format!("AI 分组 → {ai_exit}")
            } else if ob == Some("proxy") {
                format!("走代理 → {exit_desc}")
            } else if ob == Some("direct") {
                "直连（不走代理）".to_string()
            } else {
                act.or(ob).unwrap_or("None").to_string()
            };
            entry.matched = true;
            entry.rule_index = Some(idx);
            entry.reason = why;
            entry.action = act.unwrap_or("").to_string();
            entry.outbound = ob.unwrap_or("").to_string();
            entry.verdict = verdict;
            entry.geoip_hit = geoip_hit.clone();
            entry.exit = if ob == Some("ai") {
                format!("ai → {ai_exit}")
            } else {
                exit_desc.clone()
            };
            decided = true;
            break;
        }
        if !decided {
            entry.verdict = format!("默认 final → {exit_desc}");
        }
        results.push(entry);
    }
    ExplainOutput {
        ok: true,
        exit: exit_desc,
        results,
    }
}

/// 默认实现：调用真实 sing-box rule-set match 与系统 DNS 解析。
pub fn explain_domain(
    paths: &Paths,
    cfg: &Value,
    raw_inputs: &[String],
    no_dns: bool,
) -> ExplainOutput {
    let cache = RefCell::new(HashMap::new());
    let matcher = |tag: &str, dom: &str| -> Option<bool> {
        match_rule_set(paths, cfg, tag, dom, &mut cache.borrow_mut())
    };
    let resolver = |d: &str| -> Vec<String> { resolve_ips_quick(d, 2.5) };
    explain_domain_with(paths, cfg, raw_inputs, no_dns, &matcher, &resolver)
}

#[allow(dead_code)]
fn _unused_ipv6(_: Ipv6Addr) {}
