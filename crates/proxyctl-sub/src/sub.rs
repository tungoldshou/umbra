//! 订阅拉取、解析、去重、实测、落库与 `proxyctl sub` 命令入口。
//!
//! 对应 Python 版 `subcmd.py`：Clash YAML 与 URI 列表自动识别，临时 sing-box
//! 并发实测延迟后按订阅前缀替换 `nodes.json` 中的节点（保留手动节点）。

use crate::clash_yaml::clash_to_outbounds;
use crate::uri::{self, HY2_TYPE};
use anyhow::{anyhow, Result};
use chrono::{Local, TimeZone};
use proxyctl_core::apply::{
    check_config, prepared_restart, real_running_pid, RealEnv, RestartOptions,
};
use proxyctl_core::clash::{api_put, delay_test};
use proxyctl_core::config::{
    api_secret, core_path, eff_port, enabled_nodes, load_cfg, node_by_name, save_cfg, truthy,
    value_to_i64, value_to_string,
};
use proxyctl_core::io_utils::secure_write;
use proxyctl_core::render::write_config;
use proxyctl_core::Paths;
use proxyctl_sys::proc::wait_port;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 默认订阅 UA（部分机场按 UA 返回不同格式）。
pub const SUB_UA: &str = "v2rayN/7.14.5";
/// 单次节点探测超时（秒）。
pub const PROBE_TIMEOUT_SECS: u64 = 8;

// --------------------------------------------------------------------------- 输出

fn out(msg: &str) {
    println!("{msg}");
}

fn ok(msg: &str) {
    println!("✔ {msg}");
}

fn warn(msg: &str) {
    println!("! {msg}");
}

fn die(msg: &str) -> i32 {
    eprintln!("✘ {msg}");
    1
}

// --------------------------------------------------------------------------- 存储

/// 读取 `subs.json`；损坏时先留档再报错，绝不静默清空用户的订阅。
pub fn load_subs(paths: &Paths) -> Result<Value> {
    let p = paths.subs_json();
    if !p.exists() {
        return Ok(json!({"subscriptions": []}));
    }
    let parsed = fs::read_to_string(&p)
        .map_err(|e| e.to_string())
        .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()));
    let mut d = match parsed {
        Ok(v) => v,
        Err(e) => {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|x| x.as_secs())
                .unwrap_or(0);
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("subs.json");
            let bak = p.with_file_name(format!("{name}.corrupt-{secs}"));
            let bak = if fs::rename(&p, &bak).is_ok() {
                bak
            } else {
                p.clone()
            };
            return Err(anyhow!(
                "订阅文件损坏：{}\n  原因：{e}\n  已留档到：{}\n  修好后重试，或删掉该文件重新 sub add",
                p.display(),
                bak.display()
            ));
        }
    };
    let Some(obj) = d.as_object_mut() else {
        return Err(anyhow!(
            "订阅文件格式不对（顶层不是对象）：{}",
            p.display()
        ));
    };
    match obj.get("subscriptions") {
        Some(Value::Array(_)) => {}
        Some(_) => {
            return Err(anyhow!(
                "订阅文件格式不对（subscriptions 不是数组）：{}",
                p.display()
            ));
        }
        None => {
            obj.insert("subscriptions".into(), json!([]));
        }
    }
    Ok(d)
}

/// 原子保存 `subs.json`（0600，URL 里常有 token）。
pub fn save_subs(paths: &Paths, d: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(d)?;
    text.push('\n');
    secure_write(&paths.subs_json(), text.as_bytes())
}

/// 按名字取订阅条目。
pub fn sub_entry(paths: &Paths, name: &str) -> Result<Option<Value>> {
    let d = load_subs(paths)?;
    Ok(d.get("subscriptions")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|s| s.get("name").and_then(Value::as_str) == Some(name))
                .cloned()
        }))
}

// --------------------------------------------------------------------------- 拉取

fn has_uri_scheme(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once("://") else {
        return false;
    };
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

fn http_get(
    url: &str,
    ua: &str,
    timeout_secs: u64,
    proxy_port: Option<u16>,
) -> std::result::Result<String, String> {
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .user_agent(ua);
    builder = match proxy_port {
        Some(port) => {
            let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{port}"))
                .map_err(|e| e.to_string())?;
            builder.proxy(proxy)
        }
        None => builder.no_proxy(),
    };
    let client = builder.build().map_err(|e| e.to_string())?;
    let resp = client.get(url).send().map_err(|e| e.to_string())?;
    resp.text().map_err(|e| e.to_string())
}

/// 拉取订阅：本地文件 / `file://` 直接读；HTTP(S) 先直连，失败再走本机代理。
pub fn fetch_sub(
    paths: &Paths,
    url: &str,
    ua: Option<&str>,
    timeout_secs: u64,
) -> Result<String> {
    let ua = ua.filter(|s| !s.is_empty()).unwrap_or(SUB_UA);
    let local_candidate = if let Some(rest) = url.strip_prefix("file://") {
        Some(expand_tilde(rest))
    } else if !has_uri_scheme(url) {
        Some(expand_tilde(url))
    } else {
        None
    };
    if let Some(local) = local_candidate {
        if local.exists() {
            let bytes = fs::read(&local)
                .map_err(|e| anyhow!("订阅拉取失败：{}", e.to_string().chars().take(300).collect::<String>()))?;
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
        return Err(anyhow!("订阅拉取失败：文件不存在：{}", local.display()));
    }

    let mut attempts: Vec<Option<u16>> = vec![None];
    if let Ok(cfg) = load_cfg(paths, false) {
        let port = eff_port(paths, &cfg);
        if port != 0 {
            attempts.push(Some(port));
        }
    }
    let mut err = String::new();
    for proxy_port in attempts {
        match http_get(url, ua, timeout_secs, proxy_port) {
            Ok(body) => {
                let trimmed = body.trim();
                if !trimmed.is_empty() && !trimmed.starts_with('{') && !trimmed.starts_with("<!")
                {
                    return Ok(body);
                }
                err = trimmed.chars().take(300).collect();
            }
            Err(e) => {
                err = e.chars().take(300).collect();
            }
        }
    }
    Err(anyhow!("订阅拉取失败：{err}"))
}

// --------------------------------------------------------------------------- 解析与去重

/// 解析订阅文本：自动识别 Clash YAML、Base64 URI 列表与明文 URI 列表。
pub fn sub_parse(text: &str) -> Result<(Vec<Value>, Vec<Value>)> {
    let txt = uri::maybe_b64(text);
    let yaml_re = Regex::new(r"(?m)^\s*proxies\s*:").expect("valid yaml detect regex");
    if yaml_re.is_match(&txt) {
        let doc: serde_yaml::Value =
            serde_yaml::from_str(&txt).map_err(|e| anyhow!("Clash YAML 语法错误：{e}"))?;
        return Ok(clash_to_outbounds(&doc));
    }
    let pat = format!(
        r#"(?:vless|vmess|trojan|ss|{}|hy2|tuic)://[^\s"'<>\\，,]+"#,
        regex::escape(HY2_TYPE)
    );
    let link_re = Regex::new(&pat).expect("valid link regex");
    let mut seen = HashSet::new();
    let mut links = Vec::new();
    for m in link_re.find_iter(&txt) {
        let s = m.as_str().to_string();
        if seen.insert(s.clone()) {
            links.push(s);
        }
    }
    if links.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let hy2_lower = HY2_TYPE.to_lowercase();
    let mut extra = Vec::new();
    let mut rest = Vec::new();
    for l in links {
        let scheme = l
            .split_once("://")
            .map(|(p, _)| p.to_lowercase())
            .unwrap_or_default();
        if scheme == hy2_lower || scheme == "hy2" || scheme == "tuic" {
            extra.push(l);
        } else {
            rest.push(l);
        }
    }
    let (mut out, mut meta) = if rest.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        uri::parse_links(&rest)
    };
    let start_tag = out.len();
    let (o2, m2) = uri::parse_extra_uri(&extra, start_tag);
    out.extend(o2);
    meta.extend(m2);
    Ok((out, meta))
}

fn canon_json(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(*k).unwrap_or_default(),
                        canon_json(&m[*k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => {
            let parts: Vec<String> = a.iter().map(canon_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

/// 按 outbound 内容（忽略 tag）去重，保持首次出现的顺序。
pub fn dedupe_nodes(out: Vec<Value>, meta: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    let mut seen = HashSet::new();
    let mut ro = Vec::new();
    let mut rm = Vec::new();
    for (o, m) in out.into_iter().zip(meta) {
        let mut key_obj = o.clone();
        if let Some(obj) = key_obj.as_object_mut() {
            obj.remove("tag");
        }
        if seen.insert(canon_json(&key_obj)) {
            ro.push(o);
            rm.push(m);
        }
    }
    (ro, rm)
}

fn str_at<'a>(m: Option<&'a Map<String, Value>>, k: &str) -> Option<&'a str> {
    m.and_then(|m| m.get(k)).and_then(Value::as_str)
}

fn truthy_at<'a>(m: Option<&'a Map<String, Value>>, k: &str) -> Option<&'a Value> {
    m.and_then(|m| m.get(k)).filter(|v| truthy(Some(v)))
}

fn truthy_str(v: Option<&Value>, default: &str) -> String {
    match v {
        Some(v) if truthy(Some(v)) => value_to_string(v),
        _ => default.to_string(),
    }
}

/// 把 sing-box outbound 压成 `nodes.json` 的扁平节点 schema。
pub fn to_flat_node(o: &Value) -> Value {
    let t = o.get("type").and_then(Value::as_str).unwrap_or("");
    let port = value_to_i64(o.get("server_port").unwrap_or(&Value::Null))
        .filter(|p| *p != 0)
        .or_else(|| {
            value_to_i64(o.get("port").unwrap_or(&Value::Null)).filter(|p| *p != 0)
        })
        .unwrap_or(0);
    let tls = o.get("tls").and_then(Value::as_object);
    let tr = o.get("transport").and_then(Value::as_object);
    let o_obj = o.as_object();

    let mut n = Map::new();
    n.insert("type".into(), json!(t));
    n.insert(
        "server".into(),
        o.get("server").cloned().unwrap_or(Value::Null),
    );
    n.insert("port".into(), json!(port));

    let put_sni_insecure = |n: &mut Map<String, Value>| {
        if let Some(v) = truthy_at(tls, "server_name") {
            n.insert("sni".into(), v.clone());
        }
        if truthy_at(tls, "insecure").is_some() {
            n.insert("insecure".into(), json!(true));
        }
    };

    match t {
        "shadowsocks" => {
            n.insert(
                "method".into(),
                o.get("method").cloned().unwrap_or(Value::Null),
            );
            n.insert(
                "password".into(),
                o.get("password")
                    .cloned()
                    .unwrap_or(json!("")),
            );
        }
        "vless" => {
            n.insert("uuid".into(), o.get("uuid").cloned().unwrap_or(Value::Null));
            if let Some(v) = truthy_at(o_obj, "flow") {
                n.insert("flow".into(), v.clone());
            }
            put_sni_insecure(&mut n);
            let utls = tls
                .and_then(|m| m.get("utls"))
                .and_then(Value::as_object);
            if let Some(fp) = truthy_at(utls, "fingerprint") {
                n.insert("fingerprint".into(), fp.clone());
            }
            let rl = tls
                .and_then(|m| m.get("reality"))
                .and_then(Value::as_object);
            if let Some(pk) = truthy_at(rl, "public_key") {
                n.insert("public_key".into(), pk.clone());
                n.insert(
                    "short_id".into(),
                    rl.and_then(|m| m.get("short_id"))
                        .cloned()
                        .unwrap_or(json!("")),
                );
            }
            match str_at(tr, "type") {
                Some("ws") => {
                    n.insert("transport".into(), json!("ws"));
                    n.insert(
                        "path".into(),
                        json!(truthy_str(tr.and_then(|m| m.get("path")), "/")),
                    );
                    let host = tr
                        .and_then(|m| m.get("headers"))
                        .and_then(Value::as_object)
                        .and_then(|h| h.get("Host"));
                    if let Some(h) = host.filter(|v| truthy(Some(v))) {
                        n.insert("sni".into(), h.clone());
                    }
                }
                Some("grpc") => {
                    n.insert("transport".into(), json!("grpc"));
                    n.insert(
                        "path".into(),
                        json!(truthy_str(
                            tr.and_then(|m| m.get("service_name")),
                            ""
                        )),
                    );
                }
                _ => {}
            }
        }
        "vmess" => {
            n.insert("uuid".into(), o.get("uuid").cloned().unwrap_or(Value::Null));
            n.insert(
                "security".into(),
                o.get("security").cloned().unwrap_or(json!("auto")),
            );
            n.insert(
                "alter_id".into(),
                json!(value_to_i64(o.get("alter_id").unwrap_or(&Value::Null)).unwrap_or(0)),
            );
            if truthy_at(tls, "enabled").is_some() {
                n.insert("tls".into(), json!(true));
            }
            put_sni_insecure(&mut n);
            if str_at(tr, "type") == Some("ws") {
                n.insert("transport".into(), json!("ws"));
                n.insert(
                    "path".into(),
                    json!(truthy_str(tr.and_then(|m| m.get("path")), "/")),
                );
            }
        }
        "trojan" => {
            n.insert(
                "password".into(),
                o.get("password")
                    .cloned()
                    .unwrap_or(json!("")),
            );
            put_sni_insecure(&mut n);
            if str_at(tr, "type") == Some("ws") {
                n.insert("transport".into(), json!("ws"));
                n.insert(
                    "path".into(),
                    json!(truthy_str(tr.and_then(|m| m.get("path")), "/")),
                );
            }
        }
        t if t == HY2_TYPE => {
            n.insert(
                "password".into(),
                o.get("password")
                    .cloned()
                    .unwrap_or(json!("")),
            );
            put_sni_insecure(&mut n);
            if let Some(ob) = o.get("obfs").and_then(Value::as_object) {
                if let Some(typ) = ob.get("type").filter(|v| truthy(Some(v))) {
                    n.insert("obfs".into(), typ.clone());
                    n.insert(
                        "obfs_password".into(),
                        ob.get("password")
                            .cloned()
                            .unwrap_or(json!("")),
                    );
                }
            }
        }
        "tuic" => {
            n.insert("uuid".into(), o.get("uuid").cloned().unwrap_or(Value::Null));
            n.insert(
                "password".into(),
                o.get("password")
                    .cloned()
                    .unwrap_or(json!("")),
            );
            put_sni_insecure(&mut n);
        }
        _ => {}
    }
    Value::Object(n)
}

// --------------------------------------------------------------------------- 实测

/// 对单个节点做 TCP 可达性检查（供探测前快筛与测试复用）。
pub fn tcp_ok(host: &str, port: u16, timeout: Duration) -> bool {
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    let start = Instant::now();
    for addr in addrs {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            break;
        }
        if TcpStream::connect_timeout(&addr, timeout - elapsed).is_ok() {
            return true;
        }
    }
    false
}

fn tcp_screen(cand: &[(&Value, &Value)], timeout: Duration) -> Vec<bool> {
    let n = cand.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = n.min(8);
    let chunk = (n + workers - 1) / workers;
    let mut flags = vec![false; n];
    std::thread::scope(|scope| {
        for (ci, part) in flags.chunks_mut(chunk).enumerate() {
            let base = ci * chunk;
            scope.spawn(move || {
                for (i, flag) in part.iter_mut().enumerate() {
                    let o = cand[base + i].0;
                    let host = o.get("server").and_then(Value::as_str).unwrap_or("");
                    let port = value_to_i64(o.get("server_port").unwrap_or(&Value::Null))
                        .and_then(|p| u16::try_from(p).ok())
                        .unwrap_or(0);
                    *flag = port != 0 && tcp_ok(host, port, timeout);
                }
            });
        }
    });
    flags
}

fn test_ports() -> (u16, u16) {
    let base = 20000 + (std::process::id() % 2000) * 2;
    (base as u16, (base + 1) as u16)
}

fn probe_once(port: u16, timeout_secs: u64) -> Option<f64> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).ok()?;
    let client = reqwest::blocking::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let start = Instant::now();
    let resp = client
        .get("https://www.gstatic.com/generate_204")
        .send()
        .ok()?;
    if resp.status().as_u16() != 204 {
        return None;
    }
    Some(start.elapsed().as_secs_f64())
}

struct TempCore {
    child: Child,
    tmp: PathBuf,
}

impl Drop for TempCore {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.tmp);
    }
}

/// 一条实测结果：`(meta, outbound, 延迟毫秒)`，与 Python 的 `(m, o, ms)` 一致。
pub type ProbeHit = (Value, Value, i64);

/// 临时 sing-box 并发 TCP 快筛 + 真实探测（双次 204），按延迟升序返回。
///
/// 返回 `(可用节点, TCP 可达数)`；临时配置写在 `runtime/sub-test.json`（0600），
/// 结束或出错都会杀掉临时内核并删除配置。
pub fn probe_outbounds(
    paths: &Paths,
    out: &[Value],
    meta: &[Value],
    limit: Option<usize>,
    timeout_secs: u64,
) -> (Vec<ProbeHit>, usize) {
    let mut by_tag: HashMap<&str, &Value> = HashMap::new();
    for o in out {
        if let Some(tag) = o.get("tag").and_then(Value::as_str) {
            by_tag.insert(tag, o);
        }
    }
    let mut candidates: Vec<(&Value, &Value)> = Vec::new();
    for (o, m) in out.iter().zip(meta.iter()) {
        let Some(tag) = m.get("tag").and_then(Value::as_str) else {
            continue;
        };
        if !by_tag.contains_key(tag) {
            continue;
        }
        let host = o.get("server").and_then(Value::as_str).unwrap_or("");
        let port = value_to_i64(o.get("server_port").unwrap_or(&Value::Null))
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(0);
        if host.is_empty() || port == 0 {
            continue;
        }
        candidates.push((o, m));
    }
    let flags = tcp_screen(&candidates, Duration::from_secs(2));
    let mut cand: Vec<(&Value, &Value)> = candidates
        .into_iter()
        .zip(flags)
        .filter_map(|(c, ok)| ok.then_some(c))
        .collect();
    let reached = cand.len();
    if let Some(lim) = limit {
        if lim > 0 {
            cand.truncate(lim);
        }
    }
    if cand.is_empty() {
        return (Vec::new(), 0);
    }

    let tags: Vec<&str> = cand
        .iter()
        .filter_map(|(_, m)| m.get("tag").and_then(Value::as_str))
        .collect();
    if tags.is_empty() {
        return (Vec::new(), reached);
    }
    let (test_port, test_api) = test_ports();
    let secret = match api_secret(paths, true) {
        Ok(s) => s,
        Err(e) => {
            warn(&format!("读取临时内核密钥失败：{e}"));
            return (Vec::new(), reached);
        }
    };
    let mut outbounds_cfg = Vec::with_capacity(tags.len() + 2);
    outbounds_cfg.push(json!({
        "type": "selector",
        "tag": "proxy",
        "outbounds": tags,
        "default": tags[0],
    }));
    for t in &tags {
        if let Some(o) = by_tag.get(*t) {
            outbounds_cfg.push((*o).clone());
        }
    }
    outbounds_cfg.push(json!({"type": "direct", "tag": "direct"}));
    let cfg = json!({
        "log": {"level": "error"},
        "dns": {"servers": [{"type": "local", "tag": "local"}]},
        "inbounds": [{"type": "mixed", "listen": "127.0.0.1", "listen_port": test_port}],
        "outbounds": outbounds_cfg,
        "route": {"final": "proxy", "default_domain_resolver": {"server": "local"}},
        "experimental": {
            "clash_api": {
                "external_controller": format!("127.0.0.1:{test_api}"),
                "secret": secret,
            }
        },
    });
    let tmp = paths.runtime_dir().join("sub-test.json");
    let body = serde_json::to_string(&cfg).unwrap_or_default();
    if let Err(e) = secure_write(&tmp, body.as_bytes()) {
        warn(&format!("写临时配置失败：{e}"));
        return (Vec::new(), reached);
    }
    let main_cfg = load_cfg(paths, false).unwrap_or_else(|_| json!({}));
    let core = core_path(paths, &main_cfg);
    let child = match Command::new(&core)
        .arg("run")
        .arg("-c")
        .arg(&tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            warn(&format!(
                "临时内核没起来（端口 {test_port} 无响应），本次跳过实测：{e}"
            ));
            return (Vec::new(), reached);
        }
    };
    let _guard = TempCore { child, tmp };
    if !wait_port(test_port, Duration::from_secs(8)) {
        warn(&format!(
            "临时内核没起来（端口 {test_port} 无响应），本次跳过实测"
        ));
        return (Vec::new(), reached);
    }

    let mut results: Vec<ProbeHit> = Vec::new();
    for (o, m) in cand {
        let tag = m.get("tag").and_then(Value::as_str).unwrap_or("");
        if tag.is_empty() {
            continue;
        }
        if api_put(
            paths,
            "/proxies/proxy",
            &json!({"name": tag}),
            Some(test_api),
            5,
            Some(&secret),
        )
        .is_err()
        {
            continue;
        }
        let Some(t1) = probe_once(test_port, timeout_secs) else {
            continue;
        };
        let Some(t2) = probe_once(test_port, timeout_secs) else {
            continue;
        };
        let ms = ((t1.min(t2) * 1000.0).floor() as i64).max(1);
        results.push((m.clone(), o.clone(), ms));
    }
    results.sort_by_key(|x| x.2);
    (results, reached)
}

// --------------------------------------------------------------------------- 落库与调度

/// 用实测结果替换 `cfg.nodes` 里 `source == "sub:<name>"` 的节点，保留手动节点。
pub fn apply_sub_nodes(
    cfg: &mut Value,
    name: &str,
    results: &[ProbeHit],
    limit: usize,
) -> Vec<Value> {
    if !cfg.get("nodes").map(Value::is_array).unwrap_or(false) {
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert("nodes".into(), json!([]));
        }
    }
    let Some(nodes) = cfg
        .as_object_mut()
        .and_then(|o| o.get_mut("nodes"))
        .and_then(Value::as_array_mut)
    else {
        return Vec::new();
    };
    let prefix = format!("sub:{name}");
    nodes.retain(|n| n.get("source").and_then(Value::as_str) != Some(prefix.as_str()));
    let mut used: HashSet<String> = nodes
        .iter()
        .filter_map(|n| n.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    let mut new_nodes = Vec::new();
    for (idx, (m, o, ms)) in results.iter().take(limit).enumerate() {
        let mut node = to_flat_node(o);
        let base = format!("{name}-{:02}", idx + 1);
        let mut nm = base.clone();
        let mut j = 1usize;
        while used.contains(&nm) {
            j += 1;
            nm = format!("{base}x{j}");
        }
        used.insert(nm.clone());
        let Some(obj) = node.as_object_mut() else {
            continue;
        };
        obj.insert("name".into(), json!(nm));
        let proto = m.get("proto").and_then(Value::as_str).unwrap_or("");
        let host = m.get("host").and_then(Value::as_str).unwrap_or("");
        let port = m.get("port").map(value_to_string).unwrap_or_default();
        obj.insert(
            "remark".into(),
            json!(format!("{proto} {host}:{port}  {ms}ms")),
        );
        obj.insert("source".into(), json!(prefix.as_str()));
        obj.insert("latency".into(), json!(ms));
        if let Some(link) = m
            .get("link")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            obj.insert("link".into(), json!(link));
        }
        new_nodes.push(node);
    }
    nodes.extend(new_nodes.iter().cloned());
    new_nodes
}

fn num_or(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(default),
        _ => default,
    }
}

/// 当前到期的订阅名（直接读 `subs.json`，损坏时返回空，不触发留档）。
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
        let last = num_or(s.get("last_update"), 0.0);
        if now_secs - last >= hours * 3600.0 {
            due.push(name.to_string());
        }
    }
    due
}

// --------------------------------------------------------------------------- CLI 入口

#[derive(Debug, Clone)]
pub struct SubAddArgs {
    pub url: String,
    pub name: Option<String>,
    pub ua: Option<String>,
    pub interval: i64,
    pub limit: usize,
    pub no_update: bool,
}

impl Default for SubAddArgs {
    fn default() -> Self {
        Self {
            url: String::new(),
            name: None,
            ua: None,
            interval: 24,
            limit: 12,
            no_update: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SubRmArgs {
    pub name: String,
    pub yes: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SubUpdateArgs {
    pub name: Option<String>,
    pub all: bool,
    pub limit: usize,
    pub no_restart: bool,
    pub quiet: bool,
}

fn norm_limit(n: usize) -> usize {
    if n == 0 {
        12
    } else {
        n.max(1)
    }
}

fn sanitize_sub_name(name: &str) -> String {
    let re = Regex::new(r"[^0-9A-Za-z._-]+").expect("valid name regex");
    let replaced = re.replace_all(name, "-");
    let trimmed = replaced.trim_matches('-');
    let cut: String = trimmed.chars().take(24).collect();
    if cut.is_empty() {
        "sub".to_string()
    } else {
        cut
    }
}

fn default_sub_name(url: &str) -> String {
    let raw = if url.starts_with("http://") || url.starts_with("https://") {
        url::Url::parse(url)
            .ok()
            .and_then(|u| {
                u.host_str()
                    .map(|h| h.trim_matches(['[', ']']).to_string())
                    .filter(|h| !h.is_empty())
            })
            .unwrap_or_else(|| "sub".to_string())
    } else {
        Path::new(url)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| "sub".to_string())
    };
    sanitize_sub_name(&raw)
}

fn restart_now(paths: &Paths, cfg: &Value) -> bool {
    let mut opts = RestartOptions::default();
    opts.quiet = true;
    opts.do_test = false;
    prepared_restart(paths, cfg, &opts, &RealEnv).ok
}

fn update_sub_entry(d: &mut Value, idx: usize, f: impl FnOnce(&mut Map<String, Value>)) {
    if let Some(s) = d
        .get_mut("subscriptions")
        .and_then(Value::as_array_mut)
        .and_then(|a| a.get_mut(idx))
        .and_then(Value::as_object_mut)
    {
        f(s);
    }
}

/// 添加订阅；默认立刻拉取一次（`no_update` 可跳过）。
pub fn cmd_sub_add(paths: &Paths, args: &SubAddArgs) -> i32 {
    let mut d = match load_subs(paths) {
        Ok(d) => d,
        Err(e) => return die(&e.to_string()),
    };
    let url = args.url.clone();
    let name = match args.name.as_deref() {
        Some(n) if !n.is_empty() => sanitize_sub_name(n),
        _ => default_sub_name(&url),
    };
    let duplicate = d
        .get("subscriptions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .any(|s| s.get("name").and_then(Value::as_str) == Some(name.as_str()))
        })
        .unwrap_or(false);
    if duplicate {
        return die(&format!("订阅名已存在：{name}（用 --name 换个名字）"));
    }
    let entry = json!({
        "name": name,
        "url": url,
        "ua": args.ua.as_deref().filter(|s| !s.is_empty()).unwrap_or(SUB_UA),
        "interval_hours": args.interval.max(1),
        "added_at": Local::now().format("%Y-%m-%d %H:%M").to_string(),
        "last_update": 0,
        "last_ok": 0,
        "last_total": 0,
    });
    if let Some(arr) = d.get_mut("subscriptions").and_then(Value::as_array_mut) {
        arr.push(entry);
    }
    if let Err(e) = save_subs(paths, &d) {
        return die(&e.to_string());
    }
    ok(&format!("已添加订阅：{name}"));
    out(&format!("  {url}"));
    if args.no_update {
        out(&format!("  跳过首次更新；之后跑：proxyctl sub update {name}"));
        return 0;
    }
    let upd = SubUpdateArgs {
        name: Some(name),
        all: false,
        limit: norm_limit(args.limit),
        no_restart: false,
        quiet: false,
    };
    cmd_sub_update(paths, &upd)
}

/// 列出所有订阅。
pub fn cmd_sub_list(paths: &Paths) -> i32 {
    let d = match load_subs(paths) {
        Ok(d) => d,
        Err(e) => return die(&e.to_string()),
    };
    let subs = d
        .get("subscriptions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if subs.is_empty() {
        out("还没有订阅。添加：proxyctl sub add <订阅URL> --name 机场名");
        return 0;
    }
    out(&format!("订阅（{} 个）：", subs.len()));
    for s in &subs {
        let name = s.get("name").and_then(Value::as_str).unwrap_or("");
        let last_update =
            value_to_i64(s.get("last_update").unwrap_or(&Value::Null)).unwrap_or(0);
        let last = if last_update != 0 {
            Local
                .timestamp_opt(last_update, 0)
                .single()
                .map(|dt| dt.format("%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "从未".to_string())
        } else {
            "从未".to_string()
        };
        let interval =
            value_to_i64(s.get("interval_hours").unwrap_or(&Value::Null)).unwrap_or(24);
        let last_ok = value_to_i64(s.get("last_ok").unwrap_or(&Value::Null)).unwrap_or(0);
        let last_total =
            value_to_i64(s.get("last_total").unwrap_or(&Value::Null)).unwrap_or(0);
        let url = s.get("url").and_then(Value::as_str).unwrap_or("");
        out(&format!(
            "  {name:<14} 每 {interval}h  上次 {last}  可用 {last_ok}/{last_total}"
        ));
        out(&format!("    {url}"));
    }
    0
}

/// 显示某个订阅的节点（按延迟排序）。
pub fn cmd_sub_show(paths: &Paths, name: &str) -> i32 {
    let cfg = match load_cfg(paths, false) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    let prefix = format!("sub:{name}");
    let nodes: Vec<&Value> = cfg
        .get("nodes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|n| n.get("source").and_then(Value::as_str) == Some(prefix.as_str()))
                .collect()
        })
        .unwrap_or_default();
    if nodes.is_empty() {
        out(&format!(
            "订阅 {name} 还没有节点（proxyctl sub update {name}）"
        ));
        return 0;
    }
    out(&format!(
        "订阅 {name} 的节点（{} 个，按延迟排序）：",
        nodes.len()
    ));
    let active = cfg.get("active").and_then(Value::as_str).unwrap_or("");
    for n in nodes {
        let nm = n.get("name").and_then(Value::as_str).unwrap_or("");
        let mark = if active == nm { "▶" } else { " " };
        let latency = match n.get("latency") {
            Some(Value::Number(x)) => x.to_string(),
            Some(Value::String(s)) => s.clone(),
            _ => "-".to_string(),
        };
        let remark = n.get("remark").and_then(Value::as_str).unwrap_or("");
        out(&format!(" {mark} {nm:<16}{latency:>5}ms  {remark}"));
    }
    0
}

/// 删除订阅及其节点；若当前节点被删则自动切到剩余可用节点。
pub fn cmd_sub_rm(paths: &Paths, args: &SubRmArgs) -> i32 {
    let mut d = match load_subs(paths) {
        Ok(d) => d,
        Err(e) => return die(&e.to_string()),
    };
    let exists = d
        .get("subscriptions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .any(|s| s.get("name").and_then(Value::as_str) == Some(args.name.as_str()))
        })
        .unwrap_or(false);
    if !exists {
        return die(&format!("没有订阅 {}", args.name));
    }
    if !args.yes {
        return die(&format!("确认删除订阅 {} 及其节点？加 --yes", args.name));
    }
    if let Some(arr) = d.get_mut("subscriptions").and_then(Value::as_array_mut) {
        arr.retain(|s| s.get("name").and_then(Value::as_str) != Some(args.name.as_str()));
    }
    if let Err(e) = save_subs(paths, &d) {
        return die(&e.to_string());
    }
    let mut cfg = match load_cfg(paths, false) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    let prefix = format!("sub:{}", args.name);
    if let Some(arr) = cfg.get_mut("nodes").and_then(Value::as_array_mut) {
        arr.retain(|n| n.get("source").and_then(Value::as_str) != Some(prefix.as_str()));
    }
    let active = cfg
        .get("active")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !active.is_empty() && node_by_name(&cfg, &active).is_none() {
        let left = enabled_nodes(&cfg);
        let next = left
            .first()
            .and_then(|n| n.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert("active".into(), json!(next));
        }
    }
    if let Err(e) = save_cfg(paths, &cfg) {
        return die(&e.to_string());
    }
    ok(&format!("已删除订阅 {}（节点已移除）", args.name));
    let active = cfg
        .get("active")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if real_running_pid(paths).is_some() && !active.is_empty() {
        if restart_now(paths, &cfg) {
            ok(&format!("已重启，当前节点 {active}"));
        } else {
            warn("TUN 模式无法热重启：配置已保存，下次 sudo proxyctl up --tun 生效");
        }
    }
    0
}

#[allow(dead_code)] // 测试与后续调用方读取；CLI 只关心成功与否
struct UpdateOutcome {
    changed: bool,
    cfg: Value,
    fastest: Option<String>,
}

type ProbeFn<'a> = &'a dyn Fn(&[Value], &[Value], Option<usize>, u64) -> (Vec<ProbeHit>, usize);

fn update_with_probe(
    paths: &Paths,
    args: &SubUpdateArgs,
    probe: ProbeFn<'_>,
) -> std::result::Result<UpdateOutcome, String> {
    let mut d = load_subs(paths).map_err(|e| e.to_string())?;
    let target_indices: Vec<usize> = {
        let arr = d
            .get("subscriptions")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if args.all {
            (0..arr.len()).collect()
        } else if let Some(name) = args.name.as_deref() {
            arr.iter()
                .enumerate()
                .filter(|(_, s)| s.get("name").and_then(Value::as_str) == Some(name))
                .map(|(i, _)| i)
                .collect()
        } else {
            return Err("指定订阅名，或用 --all".to_string());
        }
    };
    if target_indices.is_empty() {
        return Err("订阅不存在（proxyctl sub list）".to_string());
    }
    let mut cfg = load_cfg(paths, false).map_err(|e| e.to_string())?;
    let limit = norm_limit(args.limit);
    let mut fastest: Option<String> = None;
    let mut changed = false;

    for idx in target_indices {
        let (name, url, ua) = {
            let Some(s) = d
                .get("subscriptions")
                .and_then(Value::as_array)
                .and_then(|a| a.get(idx))
            else {
                continue;
            };
            (
                s.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                s.get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                s.get("ua").and_then(Value::as_str).map(str::to_string),
            )
        };
        if !args.quiet {
            out(&format!("\n▶ 更新订阅 {name} …"));
        }
        let raw = fetch_sub(paths, &url, ua.as_deref(), 40).map_err(|e| e.to_string())?;
        let (outb, meta) = sub_parse(&raw).map_err(|e| e.to_string())?;
        let (outb, meta) = dedupe_nodes(outb, meta);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|x| x.as_secs() as i64)
            .unwrap_or(0);
        if outb.is_empty() {
            warn(&format!("  {name}: 解析出 0 个节点（格式不支持？）"));
            update_sub_entry(&mut d, idx, |s| {
                s.insert("last_update".into(), json!(now));
            });
            save_subs(paths, &d).map_err(|e| e.to_string())?;
            continue;
        }
        if !args.quiet {
            out(&format!(
                "  解析 {} 个节点 → TCP 快筛 + 真实探测（约 {} 个）…",
                outb.len(),
                outb.len().min(limit * 2)
            ));
        }
        let (results, reached) = probe(&outb, &meta, Some(limit), PROBE_TIMEOUT_SECS);
        update_sub_entry(&mut d, idx, |s| {
            s.insert("last_update".into(), json!(now));
            s.insert("last_total".into(), json!(outb.len()));
            s.insert("last_ok".into(), json!(results.len()));
        });
        save_subs(paths, &d).map_err(|e| e.to_string())?;
        if results.is_empty() {
            warn(&format!(
                "  {name}: 0 可用（TCP 可达 {reached} 个，均未通过探测）"
            ));
            continue;
        }
        let new = apply_sub_nodes(&mut cfg, &name, &results, limit);
        changed = true;
        if fastest.is_none() {
            fastest = new
                .first()
                .and_then(|n| n.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if !args.quiet {
            ok(&format!(
                "  {name}: 可用 {}/{}，写入 {} 个",
                results.len(),
                outb.len(),
                new.len()
            ));
            for n in new.iter().take(5) {
                let nm = n.get("name").and_then(Value::as_str).unwrap_or("");
                let lat = n.get("latency").and_then(Value::as_i64).unwrap_or(0);
                let remark = n.get("remark").and_then(Value::as_str).unwrap_or("");
                out(&format!("    {nm:<16}{lat:>5}ms  {remark}"));
            }
            if new.len() > 5 {
                out(&format!(
                    "    … 其余 {} 个：proxyctl sub show {name}",
                    new.len() - 5
                ));
            }
        }
    }

    if !changed {
        save_subs(paths, &d).map_err(|e| e.to_string())?;
        warn("本次没有可用节点写入，nodes.json 未改动");
        return Ok(UpdateOutcome {
            changed,
            cfg,
            fastest,
        });
    }

    let enabled_names: Vec<String> = enabled_nodes(&cfg)
        .iter()
        .filter_map(|n| n.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    let active = cfg
        .get("active")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !enabled_names.iter().any(|n| n == &active) {
        let next_active = fastest
            .clone()
            .or_else(|| enabled_names.first().cloned())
            .unwrap_or_default();
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert("active".into(), json!(next_active));
        }
        if !args.quiet {
            warn(&format!("原节点已不在可用列表 → 切到 {next_active}"));
        }
    }
    save_cfg(paths, &cfg).map_err(|e| e.to_string())?;
    write_config(paths, &cfg).map_err(|e| e.to_string())?;
    let (check_ok, check_out) = check_config(paths, &cfg);
    if !check_ok {
        return Err(format!("配置校验失败：\n{check_out}"));
    }
    if !args.quiet {
        ok("配置已生成并通过 sing-box check");
    }
    if args.no_restart {
        warn("nodes.json 已更新；重启后生效（proxyctl restart）");
        return Ok(UpdateOutcome {
            changed,
            cfg,
            fastest,
        });
    }
    if real_running_pid(paths).is_none() {
        warn("内核未运行：proxyctl up 后新节点生效");
        return Ok(UpdateOutcome {
            changed,
            cfg,
            fastest,
        });
    }
    if !restart_now(paths, &cfg) {
        warn("TUN 模式内核由 root 运行，无法热重启：配置已保存，下次 sudo proxyctl up --tun 生效");
        return Ok(UpdateOutcome {
            changed,
            cfg,
            fastest,
        });
    }
    let active_name = cfg
        .get("active")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    match delay_test(paths, &active_name, None, 5) {
        Some(ms) if ms != 0 => ok(&format!("已重启，当前节点 {active_name} 延迟 {ms} ms")),
        _ => warn(&format!(
            "已重启，但 {active_name} 延迟测试失败（看 proxyctl log）"
        )),
    }
    Ok(UpdateOutcome {
        changed,
        cfg,
        fastest,
    })
}

/// 更新订阅（`NAME` 或 `--all`）。
pub fn cmd_sub_update(paths: &Paths, args: &SubUpdateArgs) -> i32 {
    let probe = |out: &[Value], meta: &[Value], limit: Option<usize>, timeout: u64| {
        probe_outbounds(paths, out, meta, limit, timeout)
    };
    match update_with_probe(paths, args, &probe) {
        Ok(_) => 0,
        Err(msg) => die(&msg),
    }
}

// --------------------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use proxyctl_core::config::default_cfg;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    fn temp_paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: dir.path().to_path_buf(),
        };
        (dir, paths)
    }

    fn write_fake_core(paths: &Paths) {
        let bin = paths.root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let core = bin.join("sing-box");
        fs::write(&core, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&core, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn sub_parse_handles_yaml_base64_and_mixed_links() {
        let yaml = "proxies:\n  - {name: A, type: ss, server: 1.2.3.4, port: 8388, cipher: aes-256-gcm, password: pw}\n";
        let (out, meta) = sub_parse(yaml).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["type"], "shadowsocks");
        assert_eq!(out[0]["method"], "aes-256-gcm");
        assert_eq!(meta[0]["tag"], "t0");
        assert_eq!(meta[0]["proto"], "ss");

        let plain = "vless://11111111-1111-1111-1111-111111111111@example.com:443?security=tls#A\ntrojan://p%40ss@example.com:8443?sni=front.example.com#T";
        let b64 = base64::engine::general_purpose::STANDARD.encode(plain.as_bytes());
        let (out, meta) = sub_parse(&b64).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["type"], "vless");
        assert_eq!(out[1]["type"], "trojan");
        assert_eq!(meta[0]["tag"], "t0");
        assert_eq!(meta[1]["tag"], "t1");

        let dup = format!("{plain}\n{plain}");
        let (out, _) = sub_parse(&dup).unwrap();
        assert_eq!(out.len(), 2);

        let mixed = "vless://11111111-1111-1111-1111-111111111111@example.com:443?security=tls#A\nhy2://pw@hy.example.com:443?sni=hy.example.com#H\ntuic://uuid:pw@tu.example.com:443?sni=tu.example.com#U";
        let (out, meta) = sub_parse(mixed).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["type"], "vless");
        assert_eq!(out[1]["type"], HY2_TYPE);
        assert_eq!(out[2]["type"], "tuic");
        assert_eq!(meta[1]["tag"], "t1");
        assert_eq!(meta[2]["tag"], "t2");
    }

    #[test]
    fn to_flat_node_maps_singbox_outbound_fields() {
        let vless = json!({
            "type": "vless", "server": "e.com", "server_port": 443, "uuid": "u",
            "flow": "xtls-rprx-vision",
            "tls": {
                "enabled": true, "server_name": "sni.e.com", "insecure": true,
                "utls": {"fingerprint": "chrome"},
                "reality": {"public_key": "pk", "short_id": "sid"}
            },
            "transport": {"type": "ws", "path": "/ws", "headers": {"Host": "cdn.e.com"}}
        });
        let n = to_flat_node(&vless);
        assert_eq!(n["type"], "vless");
        assert_eq!(n["port"], 443);
        assert_eq!(n["flow"], "xtls-rprx-vision");
        assert_eq!(n["sni"], "cdn.e.com");
        assert_eq!(n["fingerprint"], "chrome");
        assert_eq!(n["public_key"], "pk");
        assert_eq!(n["short_id"], "sid");
        assert_eq!(n["insecure"], true);
        assert_eq!(n["transport"], "ws");
        assert_eq!(n["path"], "/ws");

        let grpc = json!({
            "type": "vless", "server": "e.com", "server_port": 8443, "uuid": "u",
            "tls": {"enabled": true, "server_name": "sni.e.com"},
            "transport": {"type": "grpc", "service_name": "svc"}
        });
        let n = to_flat_node(&grpc);
        assert_eq!(n["transport"], "grpc");
        assert_eq!(n["path"], "svc");
        assert_eq!(n["sni"], "sni.e.com");

        let hy = json!({
            "type": HY2_TYPE, "server": "h.com", "server_port": 443,
            "password": "pw",
            "tls": {"enabled": true, "server_name": "sni.h.com"},
            "obfs": {"type": "salamander", "password": "opw"}
        });
        let n = to_flat_node(&hy);
        assert_eq!(n["password"], "pw");
        assert_eq!(n["sni"], "sni.h.com");
        assert_eq!(n["obfs"], "salamander");
        assert_eq!(n["obfs_password"], "opw");

        let tuic = json!({
            "type": "tuic", "server": "t.com", "server_port": 443,
            "uuid": "uuid", "password": "pw",
            "tls": {"server_name": "sni.t.com", "insecure": true}
        });
        let n = to_flat_node(&tuic);
        assert_eq!(n["uuid"], "uuid");
        assert_eq!(n["password"], "pw");
        assert_eq!(n["sni"], "sni.t.com");
        assert_eq!(n["insecure"], true);

        let vm = json!({
            "type": "vmess", "server": "v.com", "server_port": 443, "uuid": "uuid",
            "security": "auto", "alter_id": 0,
            "tls": {"enabled": true, "server_name": "sni.v.com"},
            "transport": {"type": "ws", "path": "/vm"}
        });
        let n = to_flat_node(&vm);
        assert_eq!(n["tls"], true);
        assert_eq!(n["sni"], "sni.v.com");
        assert_eq!(n["transport"], "ws");
        assert_eq!(n["path"], "/vm");
    }

    #[test]
    fn dedupe_nodes_ignores_tag_and_apply_replaces_only_sub_nodes() {
        let yaml = r#"
proxies:
  - {name: A, type: ss, server: 1.2.3.4, port: 8388, cipher: aes-256-gcm, password: pw}
  - {name: B, type: ss, server: 1.2.3.4, port: 8388, cipher: aes-256-gcm, password: pw}
  - {name: C, type: ss, server: 1.2.3.5, port: 8388, cipher: aes-256-gcm, password: pw}
"#;
        let (out, meta) = sub_parse(yaml).unwrap();
        assert_eq!(out.len(), 3);
        let (out, meta) = dedupe_nodes(out, meta);
        assert_eq!(out.len(), 2);
        assert_eq!(meta[0]["name"], "A");
        assert_eq!(meta[1]["name"], "C");
        assert_eq!(out[0]["tag"], "t0");
        assert_eq!(out[1]["tag"], "t2");

        let mut cfg = default_cfg();
        cfg["nodes"] = json!([
            {"name": "test-01", "type": "vless", "server": "manual.example.com", "port": 443, "source": "manual"},
            {"name": "old-sub", "type": "ss", "server": "old.example.com", "port": 1, "source": "sub:test"}
        ]);
        let results: Vec<ProbeHit> = vec![
            (meta[0].clone(), out[0].clone(), 120),
            (meta[1].clone(), out[1].clone(), 35),
        ];
        let new = apply_sub_nodes(&mut cfg, "test", &results, 12);
        assert_eq!(new.len(), 2);
        assert_eq!(new[0]["name"], "test-01x2");
        assert_eq!(new[1]["name"], "test-02");
        assert_eq!(new[0]["latency"], 120);
        assert_eq!(new[0]["source"], "sub:test");
        assert_eq!(new[0]["remark"], "ss 1.2.3.4:8388  120ms");
        assert_eq!(new[0]["port"], 8388);
        assert_eq!(new[0]["server"], "1.2.3.4");
        assert_eq!(new[1]["remark"], "ss 1.2.3.5:8388  35ms");
        assert!(new[0].get("link").is_none());

        let nodes = cfg["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 3);
        assert!(nodes
            .iter()
            .any(|n| n["name"] == "test-01" && n["source"] == "manual"));
        assert!(!nodes.iter().any(|n| n["name"] == "old-sub"));

        let limited = apply_sub_nodes(&mut cfg, "limit", &results, 1);
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0]["name"], "limit-01");
        assert_eq!(cfg["nodes"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn subs_storage_corrupt_archive_and_due() {
        let (_dir, paths) = temp_paths();
        let d = load_subs(&paths).unwrap();
        assert_eq!(d["subscriptions"], json!([]));
        let d2 = json!({"subscriptions": [
            {"name": "a", "url": "u", "interval_hours": 1, "last_update": 100},
            {"name": "b", "url": "u2", "last_update": 1000}
        ]});
        save_subs(&paths, &d2).unwrap();
        let mode = fs::metadata(paths.subs_json())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(sub_entry(&paths, "b").unwrap().unwrap()["url"], "u2");
        assert!(sub_entry(&paths, "nope").unwrap().is_none());
        assert_eq!(
            subs_due_at(&paths, 100.0 + 3600.0 + 1.0),
            vec!["a".to_string()]
        );

        fs::write(paths.subs_json(), "{bad json").unwrap();
        let err = load_subs(&paths).unwrap_err().to_string();
        assert!(err.contains("订阅文件损坏"));
        assert!(!paths.subs_json().exists());
        let archived = fs::read_dir(&paths.root)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("subs.json.corrupt-")
            });
        assert!(archived);
    }

    #[test]
    fn fetch_sub_reads_local_file_and_rejects_missing() {
        let (dir, paths) = temp_paths();
        let f = dir.path().join("local-sub.yaml");
        fs::write(&f, "proxies: []\n").unwrap();
        let text = fetch_sub(&paths, f.to_str().unwrap(), None, 5).unwrap();
        assert_eq!(text, "proxies: []\n");
        let file_url = format!("file://{}", f.display());
        assert_eq!(fetch_sub(&paths, &file_url, None, 5).unwrap(), "proxies: []\n");
        let missing = dir.path().join("missing.yaml");
        let err = fetch_sub(&paths, missing.to_str().unwrap(), None, 5)
            .unwrap_err()
            .to_string();
        assert!(err.contains("订阅拉取失败"));
    }

    #[test]
    fn local_file_subscription_add_list_show_rm() {
        let (dir, paths) = temp_paths();
        let mut cfg = default_cfg();
        cfg["nodes"] = json!([{
            "name": "manual-1", "type": "vless", "server": "m.example.com",
            "port": 443, "uuid": "11111111-1111-1111-1111-111111111111",
            "source": "manual"
        }]);
        cfg["active"] = json!("manual-1");
        save_cfg(&paths, &cfg).unwrap();
        write_fake_core(&paths);

        let sub_file = dir.path().join("my-sub.yaml");
        fs::write(&sub_file, "proxies: []\n").unwrap();
        let url = sub_file.to_string_lossy().to_string();

        assert_eq!(
            cmd_sub_add(
                &paths,
                &SubAddArgs {
                    url: url.clone(),
                    name: None,
                    ua: None,
                    interval: 24,
                    limit: 12,
                    no_update: true,
                }
            ),
            0
        );
        let entry = sub_entry(&paths, "my-sub").unwrap().unwrap();
        assert_eq!(entry["url"].as_str().unwrap(), url);
        assert_eq!(entry["interval_hours"], 24);
        assert_eq!(entry["last_total"], 0);
        assert_eq!(entry["ua"], SUB_UA);

        assert_eq!(
            cmd_sub_add(
                &paths,
                &SubAddArgs {
                    url: url.clone(),
                    name: Some("my-sub".into()),
                    ua: None,
                    interval: 24,
                    limit: 12,
                    no_update: true,
                }
            ),
            1
        );
        assert_eq!(cmd_sub_list(&paths), 0);
        assert_eq!(cmd_sub_show(&paths, "my-sub"), 0);

        assert_eq!(
            cmd_sub_rm(
                &paths,
                &SubRmArgs {
                    name: "my-sub".into(),
                    yes: false,
                }
            ),
            1
        );
        assert!(sub_entry(&paths, "my-sub").unwrap().is_some());

        // 首次更新走公开 CLI：0 节点本地文件不会触发探测/内核
        assert_eq!(
            cmd_sub_add(
                &paths,
                &SubAddArgs {
                    url: url.clone(),
                    name: Some("zero".into()),
                    ua: None,
                    interval: 1,
                    limit: 12,
                    no_update: false,
                }
            ),
            0
        );
        let entry = sub_entry(&paths, "zero").unwrap().unwrap();
        assert!(entry["last_update"].as_i64().unwrap() > 0);
        assert_eq!(entry["last_ok"], 0);
        assert_eq!(entry["last_total"], 0);
        assert_eq!(
            cmd_sub_update(
                &paths,
                &SubUpdateArgs {
                    name: Some("zero".into()),
                    all: false,
                    limit: 12,
                    no_restart: false,
                    quiet: true,
                }
            ),
            0
        );
        assert_eq!(
            cmd_sub_update(
                &paths,
                &SubUpdateArgs {
                    name: None,
                    all: false,
                    limit: 12,
                    no_restart: false,
                    quiet: true,
                }
            ),
            1
        );
        assert_eq!(
            cmd_sub_update(
                &paths,
                &SubUpdateArgs {
                    name: Some("missing".into()),
                    all: false,
                    limit: 12,
                    no_restart: false,
                    quiet: true,
                }
            ),
            1
        );

        assert_eq!(
            cmd_sub_rm(
                &paths,
                &SubRmArgs {
                    name: "my-sub".into(),
                    yes: true,
                }
            ),
            0
        );
        assert!(sub_entry(&paths, "my-sub").unwrap().is_none());
        assert_eq!(
            cmd_sub_rm(
                &paths,
                &SubRmArgs {
                    name: "missing".into(),
                    yes: true,
                }
            ),
            1
        );
        let cfg = load_cfg(&paths, false).unwrap();
        assert!(cfg["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["name"] == "manual-1"));
    }

    #[test]
    fn local_file_subscription_update_with_fake_probe() {
        let (dir, paths) = temp_paths();
        let mut cfg = default_cfg();
        cfg["nodes"] = json!([
            {
                "name": "manual-1", "type": "vless", "server": "m.example.com",
                "port": 443, "uuid": "11111111-1111-1111-1111-111111111111",
                "source": "manual"
            },
            {
                "name": "local-01", "type": "vless", "server": "m2.example.com",
                "port": 443, "uuid": "22222222-2222-2222-2222-222222222222",
                "source": "manual"
            }
        ]);
        cfg["active"] = json!("manual-1");
        save_cfg(&paths, &cfg).unwrap();
        write_fake_core(&paths);

        let sub_file = dir.path().join("local.yaml");
        fs::write(
            &sub_file,
            r#"
proxies:
  - {name: "A", type: ss, server: 1.2.3.4, port: 8388, cipher: aes-256-gcm, password: pw}
  - {name: "B", type: ss, server: 1.2.3.4, port: 8388, cipher: aes-256-gcm, password: pw}
  - {name: "C", type: ss, server: 5.6.7.8, port: 8389, cipher: aes-128-gcm, password: pw2}
"#,
        )
        .unwrap();
        assert_eq!(
            cmd_sub_add(
                &paths,
                &SubAddArgs {
                    url: sub_file.to_string_lossy().to_string(),
                    name: Some("local".into()),
                    ua: Some("custom-ua".into()),
                    interval: 6,
                    limit: 12,
                    no_update: true,
                }
            ),
            0
        );

        let calls = RefCell::new(Vec::<usize>::new());
        let probe =
            |out: &[Value], meta: &[Value], limit: Option<usize>, _timeout: u64| -> (Vec<ProbeHit>, usize) {
                calls.borrow_mut().push(out.len());
                assert_eq!(out.len(), meta.len());
                assert_eq!(limit, Some(12));
                let mut hits = Vec::new();
                for (o, m) in out.iter().zip(meta) {
                    let ms = if o["server"] == "5.6.7.8" { 20 } else { 80 };
                    hits.push((m.clone(), o.clone(), ms));
                }
                hits.sort_by_key(|h| h.2);
                let reached = hits.len();
                (hits, reached)
            };
        let args = SubUpdateArgs {
            name: Some("local".into()),
            all: false,
            limit: 12,
            no_restart: false,
            quiet: true,
        };
        let outcome = update_with_probe(&paths, &args, &probe).unwrap();
        assert!(outcome.changed);
        assert_eq!(calls.borrow().as_slice(), &[2]);
        assert_eq!(outcome.fastest.as_deref(), Some("local-01x2"));

        let cfg_after = load_cfg(&paths, false).unwrap();
        let nodes = cfg_after["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 4);
        assert!(nodes
            .iter()
            .any(|n| n["name"] == "manual-1" && n["source"] == "manual"));
        assert!(nodes
            .iter()
            .any(|n| n["name"] == "local-01" && n["source"] == "manual"));
        let new_node = nodes
            .iter()
            .find(|n| n["name"] == "local-01x2")
            .unwrap();
        assert_eq!(new_node["source"], "sub:local");
        assert_eq!(new_node["latency"], 20);
        assert_eq!(new_node["remark"], "ss 5.6.7.8:8389  20ms");
        assert_eq!(new_node["port"], 8389);
        assert_eq!(cfg_after["active"], "manual-1");

        let entry = sub_entry(&paths, "local").unwrap().unwrap();
        assert_eq!(entry["last_total"], 2);
        assert_eq!(entry["last_ok"], 2);
        assert!(entry["last_update"].as_i64().unwrap() > 0);
        assert!(paths.config_json().exists());
        assert_eq!(cmd_sub_show(&paths, "local"), 0);

        let mut cfg_after = load_cfg(&paths, false).unwrap();
        cfg_after["active"] = json!("local-01x2");
        save_cfg(&paths, &cfg_after).unwrap();
        assert_eq!(
            cmd_sub_rm(
                &paths,
                &SubRmArgs {
                    name: "local".into(),
                    yes: true,
                }
            ),
            0
        );
        let cfg_final = load_cfg(&paths, false).unwrap();
        let nodes = cfg_final["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);
        assert!(nodes.iter().all(|n| n["source"] == "manual"));
        assert_eq!(cfg_final["active"], "manual-1");
    }
}
