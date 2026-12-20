//! 分享链接 → sing-box outbound 解析器。
//!
//! 对应 Python 版 `urilib.py` 的 [`maybe_b64`] / [`parse_links`]，以及
//! `subcmd.py` 的 `parse_extra_uri`（Hysteria2 / TUIC）。
//! 单条链接解析失败会被跳过，不影响同一订阅中的其它节点。

use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use url::Url;

/// Hysteria2 在 proxyctl 节点/配置里的统一类型名。
pub const HY2_TYPE: &str = "hysteria2";

fn decode_b64(input: &str) -> Option<Vec<u8>> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    // 兼容标准 Base64 与 URL-safe Base64（-/_），并自动补齐 padding。
    let normalized: String = cleaned
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let trimmed = normalized.trim_end_matches('=');
    if trimmed.len() % 4 == 1 {
        return None;
    }
    let pad = (4 - trimmed.len() % 4) % 4;
    let mut padded = String::with_capacity(trimmed.len() + pad);
    padded.push_str(trimmed);
    for _ in 0..pad {
        padded.push('=');
    }
    base64::engine::general_purpose::STANDARD
        .decode(padded.as_bytes())
        .ok()
}

/// 订阅内容可能是 Base64 包着的明文列表，也可能是明文 / JSON，自动识别。
///
/// 与 Python 版行为一致：以 `{` / `[` 开头直接原样返回；前 200 个字符
/// 只包含 Base64 字符（含标准与 URL-safe）和空白时尝试解码，失败则原样返回。
pub fn maybe_b64(text: &str) -> String {
    let s = text.trim();
    if s.is_empty() || s.starts_with('{') || s.starts_with('[') {
        return s.to_string();
    }
    let head: String = s.chars().take(200).collect();
    let looks_b64 = !head.is_empty()
        && head.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '+' | '/' | '=' | '-' | '_')
                || c.is_whitespace()
        });
    if looks_b64 {
        if let Some(bytes) = decode_b64(s) {
            return String::from_utf8_lossy(&bytes).into_owned();
        }
    }
    s.to_string()
}

fn query_map(u: &Url) -> HashMap<String, String> {
    let mut q = HashMap::new();
    for (k, v) in u.query_pairs() {
        q.insert(k.into_owned(), v.into_owned());
    }
    q
}

/// 查询参数原值（保留空字符串），对齐 Python `q.get(key)`。
fn qraw<'a>(q: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    q.get(key).map(|s| s.as_str())
}

/// 非空查询参数，对齐 Python 里 `q.get(key) or ...` 的用法。
fn qget<'a>(q: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    q.get(key).map(|s| s.as_str()).filter(|s| !s.is_empty())
}

fn url_host(u: &Url) -> Option<String> {
    u.host_str()
        .map(|h| {
            h.trim_start_matches('[')
                .trim_end_matches(']')
                .to_string()
        })
        .filter(|h| !h.is_empty())
}

fn percent_decode(s: &str) -> String {
    urlencoding::decode(s)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| s.to_string())
}

fn flag_true(v: Option<&str>) -> bool {
    matches!(
        v.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true")
    )
}

/// 把 `100` / `"100 Mbps"` 之类的带宽值解析成正整数 Mbps。
pub(crate) fn parse_mbps_str(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let tok = t.split_whitespace().next()?;
    let num: String = tok
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if num.is_empty() {
        return None;
    }
    let n = if let Ok(i) = num.parse::<i64>() {
        i
    } else {
        num.parse::<f64>().ok()?.round() as i64
    };
    if n > 0 {
        Some(n)
    } else {
        None
    }
}

fn value_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn parse_int_loose(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_vless(link: &str, tag: &str) -> Option<(Value, Value)> {
    let u = Url::parse(link).ok()?;
    let q = query_map(&u);
    let host = url_host(&u)?;
    let port = u.port().unwrap_or(443);
    let uuid = percent_decode(u.username());
    let sec = qraw(&q, "security").unwrap_or("none");
    let net = qraw(&q, "type").unwrap_or("tcp");

    let mut o = Map::new();
    o.insert("type".into(), json!("vless"));
    o.insert("server".into(), json!(host));
    o.insert("server_port".into(), json!(port));
    o.insert("uuid".into(), json!(uuid));

    if qraw(&q, "flow") == Some("xtls-rprx-vision") {
        o.insert("flow".into(), json!("xtls-rprx-vision"));
    }

    let sni = qget(&q, "sni")
        .or_else(|| qget(&q, "host"))
        .unwrap_or(host.as_str())
        .to_string();
    let enabled = sec == "tls" || sec == "reality";
    let mut tls = Map::new();
    tls.insert("enabled".into(), json!(enabled));
    tls.insert("server_name".into(), json!(sni));
    if let Some(fp) = qget(&q, "fp") {
        tls.insert("utls".into(), json!({"enabled": true, "fingerprint": fp}));
    }
    if sec == "reality" {
        tls.insert(
            "reality".into(),
            json!({
                "enabled": true,
                "public_key": qraw(&q, "pbk").unwrap_or(""),
                "short_id": qraw(&q, "sid").unwrap_or(""),
            }),
        );
    }
    if flag_true(qraw(&q, "allowInsecure")) || flag_true(qraw(&q, "insecure")) {
        tls.insert("insecure".into(), json!(true));
    }
    if enabled {
        o.insert("tls".into(), Value::Object(tls));
    }

    match net {
        "ws" => {
            let path = qraw(&q, "path").unwrap_or("/");
            let mut headers = Map::new();
            if let Some(h) = qget(&q, "host") {
                headers.insert("Host".into(), json!(h));
            }
            o.insert(
                "transport".into(),
                json!({"type": "ws", "path": path, "headers": Value::Object(headers)}),
            );
        }
        "grpc" => {
            o.insert(
                "transport".into(),
                json!({"type": "grpc", "service_name": qraw(&q, "serviceName").unwrap_or("")}),
            );
        }
        _ => {}
    }

    let meta = json!({
        "tag": tag,
        "proto": "vless",
        "link": link,
        "host": host,
        "port": port,
        "sni": qraw(&q, "sni").unwrap_or(""),
    });
    Some((Value::Object(o), meta))
}

fn parse_trojan(link: &str, tag: &str) -> Option<(Value, Value)> {
    let u = Url::parse(link).ok()?;
    let q = query_map(&u);
    let host = url_host(&u)?;
    let port = u.port().unwrap_or(443);
    let password = percent_decode(u.username());
    let sni = qget(&q, "sni")
        .or_else(|| qget(&q, "peer"))
        .unwrap_or(host.as_str())
        .to_string();
    let insecure =
        flag_true(qraw(&q, "allowInsecure")) || flag_true(qraw(&q, "insecure"));
    let o = json!({
        "type": "trojan",
        "server": host,
        "server_port": port,
        "password": password,
        "tls": {
            "enabled": true,
            "server_name": sni,
            "insecure": insecure,
        },
    });
    let meta = json!({
        "tag": tag,
        "proto": "trojan",
        "link": link,
        "host": host,
        "port": port,
        "sni": qraw(&q, "sni").unwrap_or(""),
    });
    Some((o, meta))
}

fn split_host_port(s: &str) -> Option<(String, u16)> {
    let s = s.trim().trim_end_matches('/');
    if let Some(rest) = s.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = rest[..end].to_string();
        let port = rest[end + 1..].strip_prefix(':')?.parse::<u16>().ok()?;
        if host.is_empty() || port == 0 {
            return None;
        }
        return Some((host, port));
    }
    let (host, port_s) = s.rsplit_once(':')?;
    let port = port_s.parse::<u16>().ok()?;
    if host.is_empty() || port == 0 {
        return None;
    }
    Some((host.to_string(), port))
}

fn parse_ss(link: &str, tag: &str) -> Option<(Value, Value)> {
    let rest = link.split_once("://")?.1;
    let without_frag = rest.split('#').next().unwrap_or(rest);
    let body = without_frag
        .split('?')
        .next()
        .unwrap_or(without_frag)
        .trim_end_matches('/');
    if body.is_empty() {
        return None;
    }

    let (method, password, host, port) = if let Some((userinfo, hostport)) = body.rsplit_once('@') {
        // SIP002：userinfo 可能是 Base64(method:password)，也可能是 percent-encoded 明文。
        let decoded = decode_b64(userinfo)
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|s| s.contains(':'));
        let cred = decoded.unwrap_or_else(|| percent_decode(userinfo));
        let (method, password) = cred.split_once(':')?;
        let (host, port) = split_host_port(hostport)?;
        (
            method.to_string(),
            password.to_string(),
            host,
            port,
        )
    } else {
        // 旧格式：整个 ss:// 后面的内容 Base64(method:password@host:port)。
        let decoded = decode_b64(body).and_then(|b| String::from_utf8(b).ok())?;
        let (userinfo, hostport) = decoded.rsplit_once('@')?;
        let (method, password) = userinfo.split_once(':')?;
        let (host, port) = split_host_port(hostport)?;
        (
            method.to_string(),
            password.to_string(),
            host,
            port,
        )
    };
    if method.is_empty() || host.is_empty() {
        return None;
    }
    let o = json!({
        "type": "shadowsocks",
        "server": host,
        "server_port": port,
        "method": method,
        "password": password,
    });
    let meta = json!({
        "tag": tag,
        "proto": "ss",
        "link": link,
        "host": host,
        "port": port,
        "sni": "",
    });
    Some((o, meta))
}

fn parse_vmess(link: &str, tag: &str) -> Option<(Value, Value)> {
    let rest = link.split_once("://")?.1;
    let payload = rest.split('#').next().unwrap_or(rest).trim();
    let bytes = decode_b64(payload)?;
    let text = String::from_utf8_lossy(&bytes);
    let d: Value = serde_json::from_str(&text).ok()?;
    let obj = d.as_object()?;

    let admitted = value_string(obj.get("add")).trim().to_string();
    if admitted.is_empty() {
        return None;
    }
    let port_val = obj.get("port")?;
    let port = match port_val {
        Value::Number(n) => {
            let p = n.as_u64()?;
            if p == 0 || p > u16::MAX as u64 {
                return None;
            }
            p as u16
        }
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let p = t.parse::<u32>().ok()?;
            if p == 0 || p > u16::MAX as u32 {
                return None;
            }
            p as u16
        }
        _ => return None,
    };
    let uuid = obj.get("id")?.as_str()?.to_string();
    let net = obj.get("net").and_then(|v| v.as_str()).unwrap_or("tcp");
    let alter_id = parse_int_loose(obj.get("aid")).unwrap_or(0);

    let mut o = Map::new();
    o.insert("type".into(), json!("vmess"));
    o.insert("server".into(), json!(admitted));
    o.insert("server_port".into(), json!(port));
    o.insert("uuid".into(), json!(uuid));
    o.insert("security".into(), json!("auto"));
    o.insert("alter_id".into(), json!(alter_id));

    if value_string(obj.get("tls")).trim().eq_ignore_ascii_case("tls") {
        let sni = obj
            .get("sni")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                obj.get("host")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(admitted.as_str());
        o.insert(
            "tls".into(),
            json!({"enabled": true, "server_name": sni, "insecure": true}),
        );
    }
    if net == "ws" {
        let path = obj
            .get("path")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "/".to_string());
        let mut headers = Map::new();
        if let Some(h) = obj
            .get("host")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            headers.insert("Host".into(), json!(h));
        }
        o.insert(
            "transport".into(),
            json!({"type": "ws", "path": path, "headers": Value::Object(headers)}),
        );
    }

    let meta = json!({
        "tag": tag,
        "proto": "vmess",
        "link": link,
        "host": admitted,
        "port": port,
        "sni": obj.get("sni").and_then(|v| v.as_str()).unwrap_or(""),
    });
    Some((Value::Object(o), meta))
}

fn parse_extra(link: &str, proto: &str, tag: &str) -> Option<(Value, Value)> {
    let u = Url::parse(link).ok()?;
    let q = query_map(&u);
    let host = url_host(&u)?;
    let port = u.port().unwrap_or(443);

    if proto == HY2_TYPE || proto == "hy2" {
        let mut auth = percent_decode(u.username());
        if let Some(pw) = u.password() {
            if !pw.is_empty() {
                auth = format!("{auth}:{}", percent_decode(pw));
            }
        }
        let sni = qget(&q, "sni")
            .or_else(|| qget(&q, "peer"))
            .unwrap_or(host.as_str())
            .to_string();
        let insecure = flag_true(qraw(&q, "insecure"))
            || flag_true(qraw(&q, "allowInsecure"));
        let mut o = Map::new();
        o.insert("type".into(), json!(HY2_TYPE));
        o.insert("server".into(), json!(host));
        o.insert("server_port".into(), json!(port));
        o.insert("password".into(), json!(auth));
        o.insert(
            "tls".into(),
            json!({"enabled": true, "server_name": sni, "insecure": insecure}),
        );
        if let Some(obfs) = qget(&q, "obfs") {
            o.insert(
                "obfs".into(),
                json!({
                    "type": obfs,
                    "password": qraw(&q, "obfs-password").unwrap_or(""),
                }),
            );
        }
        if let Some(up) = qraw(&q, "upmbps").and_then(parse_mbps_str) {
            o.insert("up_mbps".into(), json!(up));
        }
        if let Some(down) = qraw(&q, "downmbps").and_then(parse_mbps_str) {
            o.insert("down_mbps".into(), json!(down));
        }
        let meta = json!({
            "tag": tag,
            "proto": HY2_TYPE,
            "link": link,
            "host": host,
            "port": port,
            "sni": qraw(&q, "sni").unwrap_or(""),
        });
        return Some((Value::Object(o), meta));
    }

    if proto == "tuic" {
        let uuid = percent_decode(u.username());
        let password = percent_decode(u.password().unwrap_or(""));
        let sni = qget(&q, "sni").unwrap_or(host.as_str()).to_string();
        let insecure = flag_true(qraw(&q, "insecure"))
            || flag_true(qraw(&q, "allowInsecure"));
        let alpn: Vec<String> = qget(&q, "alpn")
            .unwrap_or("h3")
            .split(',')
            .map(|s| s.to_string())
            .collect();
        let o = json!({
            "type": "tuic",
            "server": host,
            "server_port": port,
            "uuid": uuid,
            "password": password,
            "tls": {
                "enabled": true,
                "server_name": sni,
                "insecure": insecure,
                "alpn": alpn,
            },
        });
        let meta = json!({
            "tag": tag,
            "proto": "tuic",
            "link": link,
            "host": host,
            "port": port,
            "sni": qraw(&q, "sni").unwrap_or(""),
        });
        return Some((o, meta));
    }

    None
}

fn parse_one(link: &str, tag: &str) -> Option<(Value, Value)> {
    let (proto_raw, _) = link.split_once("://")?;
    let proto = proto_raw.to_ascii_lowercase();
    match proto.as_str() {
        "vless" => parse_vless(link, tag),
        "trojan" => parse_trojan(link, tag),
        "ss" => parse_ss(link, tag),
        "vmess" => parse_vmess(link, tag),
        HY2_TYPE | "hy2" | "tuic" => parse_extra(link, &proto, tag),
        _ => None,
    }
}

/// 把分享链接解析成 `(outbounds, meta)`。
///
/// 支持 `vless://`、`vmess://`、`trojan://`、`ss://`（SIP002 与旧 Base64 格式）、
/// `hysteria2://` / `hy2://`、`tuic://`。meta 与 outbounds 一一对应
/// （`tag` 相同），供上层做延迟排序与来源标记使用。
pub fn parse_links(links: &[String]) -> (Vec<Value>, Vec<Value>) {
    let mut out = Vec::new();
    let mut meta = Vec::new();
    for link in links {
        let tag = format!("t{}", out.len());
        if let Some((o, m)) = parse_one(link, &tag) {
            out.push(o);
            meta.push(m);
        }
    }
    (out, meta)
}

/// 解析 `hysteria2` / `hy2` / `tuic` 链接，tag 从 `start_tag` 开始编号。
///
/// 对应 Python `subcmd.py` 的 `parse_extra_uri(links, start_tag)`。
pub fn parse_extra_uri(links: &[String], start_tag: usize) -> (Vec<Value>, Vec<Value>) {
    let mut out = Vec::new();
    let mut meta = Vec::new();
    for link in links {
        let proto = link
            .split_once("://")
            .map(|(p, _)| p.to_ascii_lowercase())
            .unwrap_or_default();
        if !(proto == HY2_TYPE || proto == "hy2" || proto == "tuic") {
            continue;
        }
        let tag = format!("t{}", start_tag + out.len());
        if let Some((o, m)) = parse_one(link, &tag) {
            out.push(o);
            meta.push(m);
        }
    }
    (out, meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn links(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn maybe_b64_handles_standard_urlsafe_unpadded_and_plain() {
        let plain = "vless://11111111-1111-1111-1111-111111111111@example.com:443?security=tls#A";
        let standard = base64::engine::general_purpose::STANDARD.encode(plain.as_bytes());
        assert_eq!(maybe_b64(&standard), plain);

        let urlsafe = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(plain.as_bytes());
        assert_eq!(maybe_b64(&urlsafe), plain);

        let wrapped = format!("  {standard}\n");
        assert_eq!(maybe_b64(&wrapped), plain);

        assert_eq!(maybe_b64("{\"a\":1}"), "{\"a\":1}");
        assert_eq!(maybe_b64("[1,2]"), "[1,2]");
        assert_eq!(maybe_b64("vless://x@y:443"), "vless://x@y:443");
        assert_eq!(maybe_b64(""), "");
    }

    #[test]
    fn parses_vless_reality_ws_and_grpc() {
        let reality = "vless://11111111-1111-1111-1111-111111111111@example.com:443?security=reality&sni=www.example.com&fp=chrome&pbk=PUBKEY&sid=abcd&flow=xtls-rprx-vision&type=tcp#Reality";
        let grpc = "vless://22222222-2222-2222-2222-222222222222@example.net:8443?security=tls&sni=sni.example.net&type=grpc&serviceName=svc&allowInsecure=1#gRPC";
        let ws = "vless://33333333-3333-3333-3333-333333333333@example.org:80?security=none&type=ws&path=%2Fws&host=cdn.example.org#WS";
        let (out, meta) = parse_links(&links(&[reality, grpc, ws]));
        assert_eq!(out.len(), 3);

        let o0 = &out[0];
        assert_eq!(o0["type"], "vless");
        assert_eq!(o0["server"], "example.com");
        assert_eq!(o0["server_port"], 443);
        assert_eq!(o0["uuid"], "11111111-1111-1111-1111-111111111111");
        assert_eq!(o0["flow"], "xtls-rprx-vision");
        assert_eq!(o0["tls"]["enabled"], true);
        assert_eq!(o0["tls"]["server_name"], "www.example.com");
        assert_eq!(o0["tls"]["utls"]["fingerprint"], "chrome");
        assert_eq!(o0["tls"]["reality"]["public_key"], "PUBKEY");
        assert_eq!(o0["tls"]["reality"]["short_id"], "abcd");
        assert!(o0.get("transport").is_none());

        let o1 = &out[1];
        assert_eq!(o1["server_port"], 8443);
        assert_eq!(o1["tls"]["insecure"], true);
        assert_eq!(o1["transport"]["type"], "grpc");
        assert_eq!(o1["transport"]["service_name"], "svc");

        let o2 = &out[2];
        assert!(o2.get("tls").is_none());
        assert_eq!(o2["transport"]["type"], "ws");
        assert_eq!(o2["transport"]["path"], "/ws");
        assert_eq!(o2["transport"]["headers"]["Host"], "cdn.example.org");
        assert_eq!(meta[2]["sni"], "");
        assert_eq!(meta[2]["tag"], "t2");
    }

    #[test]
    fn parses_trojan() {
        let link = "trojan://p%40ss@example.com:8443?sni=front.example.com&allowInsecure=1#TJ";
        let (out, meta) = parse_links(&links(&[link]));
        assert_eq!(out.len(), 1);
        let o = &out[0];
        assert_eq!(o["type"], "trojan");
        assert_eq!(o["server"], "example.com");
        assert_eq!(o["server_port"], 8443);
        assert_eq!(o["password"], "p@ss");
        assert_eq!(o["tls"]["enabled"], true);
        assert_eq!(o["tls"]["server_name"], "front.example.com");
        assert_eq!(o["tls"]["insecure"], true);
        assert_eq!(meta[0]["proto"], "trojan");
        assert_eq!(meta[0]["sni"], "front.example.com");
    }

    #[test]
    fn parses_shadowsocks_sip002_and_legacy() {
        let cred = base64::engine::general_purpose::STANDARD.encode("aes-256-gcm:secret");
        let sip002_b64 = format!("ss://{cred}@1.2.3.4:8388#B64");
        let sip002_plain = "ss://aes-128-gcm:p%40ss@example.com:8389/?plugin=obfs-local#Plain";
        let legacy_inner = "chacha20-ietf-poly1305:pw@5.6.7.8:8390";
        let legacy = format!(
            "ss://{}#Legacy",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(legacy_inner)
        );
        let ipv6 = format!("ss://{cred}@[2001:db8::1]:8391#V6");
        let (out, meta) = parse_links(&links(&[
            &sip002_b64,
            sip002_plain,
            &legacy,
            &ipv6,
        ]));
        assert_eq!(out.len(), 4);
        assert_eq!(out[0]["type"], "shadowsocks");
        assert_eq!(out[0]["method"], "aes-256-gcm");
        assert_eq!(out[0]["password"], "secret");
        assert_eq!(out[0]["server_port"], 8388);
        assert_eq!(out[1]["method"], "aes-128-gcm");
        assert_eq!(out[1]["password"], "p@ss");
        assert_eq!(out[1]["server"], "example.com");
        assert_eq!(out[2]["method"], "chacha20-ietf-poly1305");
        assert_eq!(out[2]["password"], "pw");
        assert_eq!(out[2]["server"], "5.6.7.8");
        assert_eq!(out[2]["server_port"], 8390);
        assert_eq!(out[3]["server"], "2001:db8::1");
        assert_eq!(out[3]["server_port"], 8391);
        assert_eq!(meta[0]["proto"], "ss");
    }

    #[test]
    fn parses_vmess_json_base64() {
        let payload = json!({
            "v": "2",
            "ps": "HK",
            "add": "hk.example.com",
            "port": "443",
            "id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "aid": "2",
            "net": "ws",
            "type": "none",
            "host": "cdn.example.com",
            "path": "/vmess",
            "tls": "tls",
            "sni": "sni.example.com"
        });
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let link = format!("vmess://{encoded}#HK");
        let (out, meta) = parse_links(&links(&[&link]));
        assert_eq!(out.len(), 1);
        let o = &out[0];
        assert_eq!(o["type"], "vmess");
        assert_eq!(o["server"], "hk.example.com");
        assert_eq!(o["server_port"], 443);
        assert_eq!(o["uuid"], "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa");
        assert_eq!(o["security"], "auto");
        assert_eq!(o["alter_id"], 2);
        assert_eq!(o["tls"]["enabled"], true);
        assert_eq!(o["tls"]["server_name"], "sni.example.com");
        assert_eq!(o["tls"]["insecure"], true);
        assert_eq!(o["transport"]["type"], "ws");
        assert_eq!(o["transport"]["path"], "/vmess");
        assert_eq!(o["transport"]["headers"]["Host"], "cdn.example.com");
        assert_eq!(meta[0]["proto"], "vmess");
        assert_eq!(meta[0]["sni"], "sni.example.com");

        // 无效 vmess 被跳过，不影响后续有效链接。
        let (out2, _) = parse_links(&links(&["vmess://not-json", "trojan://pw@h.example:443"]));
        assert_eq!(out2.len(), 1);
        assert_eq!(out2[0]["type"], "trojan");
    }

    #[test]
    fn parses_hy2_with_obfs_and_bandwidth() {
        let link = "hy2://pass%40word@hy.example.com:8443/?sni=real.example.com&insecure=1&obfs=salamander&obfs-password=obfspw&upmbps=100&downmbps=200%20Mbps#HY";
        let (out, meta) = parse_links(&links(&[link]));
        assert_eq!(out.len(), 1);
        let o = &out[0];
        assert_eq!(o["type"], HY2_TYPE);
        assert_eq!(o["server"], "hy.example.com");
        assert_eq!(o["server_port"], 8443);
        assert_eq!(o["password"], "pass@word");
        assert_eq!(o["tls"]["enabled"], true);
        assert_eq!(o["tls"]["server_name"], "real.example.com");
        assert_eq!(o["tls"]["insecure"], true);
        assert_eq!(o["obfs"]["type"], "salamander");
        assert_eq!(o["obfs"]["password"], "obfspw");
        assert_eq!(o["up_mbps"], 100);
        assert_eq!(o["down_mbps"], 200);
        assert_eq!(meta[0]["proto"], HY2_TYPE);
        assert_eq!(meta[0]["sni"], "real.example.com");

        // 用户名 + 密码形式，以及 start_tag 偏移。
        let link2 = "hysteria2://user:pw@h.example:443?peer=peer.example";
        let (o2, m2) = parse_extra_uri(&links(&[link2]), 5);
        assert_eq!(o2.len(), 1);
        assert_eq!(o2[0]["password"], "user:pw");
        assert_eq!(o2[0]["tls"]["server_name"], "peer.example");
        assert_eq!(m2[0]["tag"], "t5");
    }

    #[test]
    fn parses_tuic() {
        let link = "tuic://uuid-1:pass%20word@tu.example.com:9443?sni=tu-sni.example&insecure=true&alpn=h3,h2#TUIC";
        let (out, meta) = parse_links(&links(&[link]));
        assert_eq!(out.len(), 1);
        let o = &out[0];
        assert_eq!(o["type"], "tuic");
        assert_eq!(o["server"], "tu.example.com");
        assert_eq!(o["server_port"], 9443);
        assert_eq!(o["uuid"], "uuid-1");
        assert_eq!(o["password"], "pass word");
        assert_eq!(o["tls"]["server_name"], "tu-sni.example");
        assert_eq!(o["tls"]["insecure"], true);
        assert_eq!(o["tls"]["alpn"], json!(["h3", "h2"]));
        assert_eq!(meta[0]["proto"], "tuic");
    }

    #[test]
    fn skips_unsupported_and_malformed_links() {
        let (out, meta) = parse_links(&links(&[
            "http://example.com",
            "vless://@:443",
            "ss://not-base64",
            "vmess://",
            "trojan://pw@ok.example:443",
        ]));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["type"], "trojan");
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0]["tag"], "t0");
    }
}
