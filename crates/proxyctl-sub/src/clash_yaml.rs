//! Clash / Mihomo YAML `proxies:` → sing-box outbound 转换。
//!
//! 对应 Python 版 `subcmd.py` 的 `clash_to_outbounds`：只覆盖 proxyctl 支持的
//! 协议（ss / vmess / vless / trojan / hysteria2 / tuic），单条节点异常时
//! 跳过，不影响同一订阅里的其它节点。

use crate::uri::HY2_TYPE;
use serde_json::{json, Map, Value};
use serde_yaml::Value as Yaml;

fn yget<'a>(v: &'a Yaml, key: &str) -> Option<&'a Yaml> {
    let m = v.as_mapping()?;
    for (k, val) in m {
        if k.as_str() == Some(key) {
            return Some(val);
        }
    }
    None
}

fn yget_opt<'a>(v: Option<&'a Yaml>, key: &str) -> Option<&'a Yaml> {
    v.and_then(|x| yget(x, key))
}

fn ystr(v: Option<&Yaml>) -> Option<String> {
    match v? {
        Yaml::String(s) => Some(s.clone()),
        Yaml::Number(n) => Some(n.to_string()),
        Yaml::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 非空字符串字段，空值回退默认值（对齐 Python `x or default`）。
fn ystr_or(v: Option<&Yaml>, default: &str) -> String {
    match v.and_then(|x| ystr(Some(x))) {
        Some(s) if !s.is_empty() => s,
        _ => default.to_string(),
    }
}

/// 标量转字符串，缺失/null 给空串。
fn ystr_empty(v: Option<&Yaml>) -> String {
    match v {
        None | Some(Yaml::Null) => String::new(),
        Some(Yaml::String(s)) => s.clone(),
        Some(Yaml::Number(n)) => n.to_string(),
        Some(Yaml::Bool(b)) => b.to_string(),
        Some(Yaml::Tagged(t)) => ystr_empty(Some(&t.value)),
        Some(other) => serde_yaml::to_string(other)
            .unwrap_or_default()
            .trim()
            .to_string(),
    }
}

fn ytruthy(v: Option<&Yaml>) -> bool {
    match v {
        None | Some(Yaml::Null) => false,
        Some(Yaml::Bool(b)) => *b,
        Some(Yaml::Number(n)) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
        Some(Yaml::String(s)) => !s.is_empty(),
        Some(Yaml::Sequence(a)) => !a.is_empty(),
        Some(Yaml::Mapping(m)) => !m.is_empty(),
        Some(Yaml::Tagged(t)) => ytruthy(Some(&t.value)),
    }
}

fn yint(v: Option<&Yaml>) -> Option<i64> {
    match v? {
        Yaml::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|u| u as i64))
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Yaml::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                t.parse::<i64>()
                    .ok()
                    .or_else(|| t.parse::<f64>().ok().map(|f| f.trunc() as i64))
            }
        }
        Yaml::Bool(b) => Some(if *b { 1 } else { 0 }),
        Yaml::Tagged(t) => yint(Some(&t.value)),
        _ => None,
    }
}

fn ws_path(ws: Option<&Yaml>) -> String {
    ystr_or(yget_opt(ws, "path"), "/")
}

fn host_or_sni(sni: &str, host: &str) -> String {
    if sni.is_empty() {
        host.to_string()
    } else {
        sni.to_string()
    }
}

fn make_meta(proto: &str, p: &Yaml, host: &str, port: i64, sni: &str) -> Value {
    json!({
        "proto": proto,
        "link": "",
        "host": host,
        "port": port,
        "sni": sni,
        "name": ystr_or(yget(p, "name"), ""),
    })
}

fn convert_one(p: &Yaml) -> Option<(Value, Value)> {
    if !p.is_mapping() {
        return None;
    }
    let t = ystr_or(yget(p, "type"), "").to_lowercase();
    let host = ystr(yget(p, "server")).unwrap_or_default();
    if host.is_empty() {
        return None;
    }
    let port = yint(yget(p, "port")).unwrap_or(0);
    if !(1..=65535).contains(&port) {
        return None;
    }

    let sni = {
        let a = ystr_or(yget(p, "servername"), "");
        if a.is_empty() {
            ystr_or(yget(p, "sni"), "")
        } else {
            a
        }
    };
    let ws = yget(p, "ws-opts");
    let grpc = yget(p, "grpc-opts");
    let insecure = ytruthy(yget(p, "skip-cert-verify"));
    let server_name = host_or_sni(&sni, &host);
    let network = ystr_or(yget(p, "network"), "");

    let mut o = Map::new();
    o.insert("type".into(), json!(t));
    o.insert("server".into(), json!(host));
    o.insert("server_port".into(), json!(port));

    match t.as_str() {
        "ss" | "shadowsocks" => {
            o.insert("type".into(), json!("shadowsocks"));
            o.insert(
                "method".into(),
                json!(ystr_or(yget(p, "cipher"), "")),
            );
            o.insert(
                "password".into(),
                json!(ystr_empty(yget(p, "password"))),
            );
        }
        "vmess" => {
            o.insert("uuid".into(), json!(ystr_empty(yget(p, "uuid"))));
            o.insert(
                "security".into(),
                json!(ystr_or(yget(p, "cipher"), "auto")),
            );
            o.insert(
                "alter_id".into(),
                json!(yint(yget(p, "alterId")).unwrap_or(0)),
            );
            if ytruthy(yget(p, "tls")) {
                o.insert(
                    "tls".into(),
                    json!({
                        "enabled": true,
                        "server_name": server_name,
                        "insecure": insecure,
                    }),
                );
            }
            if network == "ws" {
                let mut headers = Map::new();
                if let Some(h) =
                    yget_opt(yget_opt(ws, "headers"), "Host").and_then(|x| ystr(Some(x)))
                {
                    if !h.is_empty() {
                        headers.insert("Host".into(), json!(h));
                    }
                }
                o.insert(
                    "transport".into(),
                    json!({
                        "type": "ws",
                        "path": ws_path(ws),
                        "headers": Value::Object(headers),
                    }),
                );
            }
        }
        "vless" => {
            o.insert("uuid".into(), json!(ystr_empty(yget(p, "uuid"))));
            if ystr_or(yget(p, "flow"), "") == "xtls-rprx-vision" {
                o.insert("flow".into(), json!("xtls-rprx-vision"));
            }
            let ro = yget(p, "reality-opts");
            let mut tls = Map::new();
            tls.insert("enabled".into(), json!(true));
            tls.insert("server_name".into(), json!(server_name));
            let fp = ystr_or(yget(p, "client-fingerprint"), "");
            if !fp.is_empty() {
                tls.insert(
                    "utls".into(),
                    json!({"enabled": true, "fingerprint": fp}),
                );
            }
            if let Some(pk) = yget_opt(ro, "public-key")
                .filter(|v| ytruthy(Some(v)))
                .and_then(|v| ystr(Some(v)))
            {
                let sid = ystr_empty(yget_opt(ro, "short-id"));
                tls.insert(
                    "reality".into(),
                    json!({
                        "enabled": true,
                        "public_key": pk,
                        "short_id": sid,
                    }),
                );
            }
            if insecure {
                tls.insert("insecure".into(), json!(true));
            }
            o.insert("tls".into(), Value::Object(tls));
            if network == "ws" {
                o.insert(
                    "transport".into(),
                    json!({"type": "ws", "path": ws_path(ws)}),
                );
            } else if network == "grpc" {
                let sn = ystr_empty(yget_opt(grpc, "grpc-service-name"));
                o.insert(
                    "transport".into(),
                    json!({"type": "grpc", "service_name": sn}),
                );
            }
        }
        "trojan" => {
            o.insert(
                "password".into(),
                json!(ystr_empty(yget(p, "password"))),
            );
            o.insert(
                "tls".into(),
                json!({
                    "enabled": true,
                    "server_name": server_name,
                    "insecure": insecure,
                }),
            );
            if let Some(path) = yget_opt(ws, "path")
                .filter(|v| ytruthy(Some(v)))
                .and_then(|v| ystr(Some(v)))
            {
                o.insert(
                    "transport".into(),
                    json!({"type": "ws", "path": path}),
                );
            }
        }
        _ if t == HY2_TYPE || t == "hy2" => {
            o.insert("type".into(), json!(HY2_TYPE));
            let pw = yget(p, "password")
                .filter(|v| ytruthy(Some(v)))
                .map(|v| ystr_empty(Some(v)))
                .or_else(|| {
                    yget(p, "auth")
                        .filter(|v| ytruthy(Some(v)))
                        .map(|v| ystr_empty(Some(v)))
                })
                .unwrap_or_default();
            o.insert("password".into(), json!(pw));
            o.insert(
                "tls".into(),
                json!({
                    "enabled": true,
                    "server_name": server_name,
                    "insecure": insecure,
                }),
            );
            if let (Some(obfs), Some(obfs_pw)) = (
                yget(p, "obfs").filter(|v| ytruthy(Some(v))),
                yget(p, "obfs-password").filter(|v| ytruthy(Some(v))),
            ) {
                o.insert(
                    "obfs".into(),
                    json!({
                        "type": ystr_empty(Some(obfs)),
                        "password": ystr_empty(Some(obfs_pw)),
                    }),
                );
            }
        }
        "tuic" => {
            o.insert("uuid".into(), json!(ystr_empty(yget(p, "uuid"))));
            o.insert(
                "password".into(),
                json!(ystr_empty(yget(p, "password"))),
            );
            o.insert(
                "tls".into(),
                json!({
                    "enabled": true,
                    "server_name": server_name,
                    "insecure": insecure,
                }),
            );
        }
        _ => return None,
    }

    let meta = make_meta(&t, p, &host, port, &sni);
    Some((Value::Object(o), meta))
}

/// 把 Clash / Mihomo YAML 文档里的 `proxies:` 列表转成
/// `(outbounds, meta)`，tag 从 `t0` 开始递增，meta 与 outbounds 一一对应。
pub fn clash_to_outbounds(doc: &Yaml) -> (Vec<Value>, Vec<Value>) {
    let mut out = Vec::new();
    let mut meta = Vec::new();
    let proxies = yget(doc, "proxies")
        .and_then(|v| v.as_sequence())
        .cloned()
        .unwrap_or_default();
    for p in &proxies {
        let Some((mut o, mut m)) = convert_one(p) else {
            continue;
        };
        let tag = format!("t{}", out.len());
        if let Some(obj) = o.as_object_mut() {
            obj.insert("tag".into(), json!(tag));
        }
        if let Some(obj) = m.as_object_mut() {
            obj.insert("tag".into(), json!(tag));
        }
        out.push(o);
        meta.push(m);
    }
    (out, meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uri::HY2_TYPE;

    fn sample() -> String {
        format!(
            r#"
proxies:
  - name: "SS-1"
    type: ss
    server: 1.2.3.4
    port: 8388
    cipher: aes-256-gcm
    password: "pw#1"
    skip-cert-verify: true
  - name: "VMESS-1"
    type: vmess
    server: vm.example.com
    port: "443"
    uuid: 11111111-1111-1111-1111-111111111111
    alterId: 2
    cipher: auto
    tls: true
    servername: sni.vm.example.com
    network: ws
    ws-opts:
      path: /ws
      headers:
        Host: cdn.example.com
  - name: "VLESS-1"
    type: vless
    server: vl.example.com
    port: 443
    uuid: 22222222-2222-2222-2222-222222222222
    flow: xtls-rprx-vision
    servername: www.example.com
    client-fingerprint: chrome
    network: grpc
    grpc-opts:
      grpc-service-name: svc
    reality-opts:
      public-key: PUBKEY
      short-id: abcd
    skip-cert-verify: true
  - name: "TROJAN-1"
    type: trojan
    server: tj.example.com
    port: 8443
    password: tpw
    sni: front.example.com
    ws-opts:
      path: /tj
  - name: "HY2-1"
    type: {HY2_TYPE}
    server: hy.example.com
    port: 9443
    password: hpw
    sni: real.example.com
    obfs: salamander
    obfs-password: obfs-pw
  - name: "TUIC-1"
    type: tuic
    server: tu.example.com
    port: 10443
    uuid: 33333333-3333-3333-3333-333333333333
    password: tupw
    sni: tu-sni.example.com
  - name: "BAD"
    type: wireguard
    server: wg.example.com
    port: 51820
  - name: "NO-PORT"
    type: ss
    server: 5.6.7.8
    port: 0
"#
        )
    }

    #[test]
    fn converts_all_supported_protocols() {
        let doc: Yaml = serde_yaml::from_str(&sample()).unwrap();
        let (out, meta) = clash_to_outbounds(&doc);
        assert_eq!(out.len(), 6);
        assert_eq!(meta.len(), 6);
        for (i, o) in out.iter().enumerate() {
            assert_eq!(o["tag"], format!("t{i}"));
            assert_eq!(meta[i]["tag"], format!("t{i}"));
        }

        let ss = &out[0];
        assert_eq!(ss["type"], "shadowsocks");
        assert_eq!(ss["server"], "1.2.3.4");
        assert_eq!(ss["server_port"], 8388);
        assert_eq!(ss["method"], "aes-256-gcm");
        assert_eq!(ss["password"], "pw#1");
        assert_eq!(meta[0]["proto"], "ss");
        assert_eq!(meta[0]["name"], "SS-1");

        let vm = &out[1];
        assert_eq!(vm["type"], "vmess");
        assert_eq!(vm["server_port"], 443);
        assert_eq!(vm["uuid"], "11111111-1111-1111-1111-111111111111");
        assert_eq!(vm["security"], "auto");
        assert_eq!(vm["alter_id"], 2);
        assert_eq!(vm["tls"]["enabled"], true);
        assert_eq!(vm["tls"]["server_name"], "sni.vm.example.com");
        assert_eq!(vm["tls"]["insecure"], false);
        assert_eq!(vm["transport"]["type"], "ws");
        assert_eq!(vm["transport"]["path"], "/ws");
        assert_eq!(vm["transport"]["headers"]["Host"], "cdn.example.com");

        let vl = &out[2];
        assert_eq!(vl["type"], "vless");
        assert_eq!(vl["flow"], "xtls-rprx-vision");
        assert_eq!(vl["tls"]["server_name"], "www.example.com");
        assert_eq!(vl["tls"]["utls"]["fingerprint"], "chrome");
        assert_eq!(vl["tls"]["reality"]["public_key"], "PUBKEY");
        assert_eq!(vl["tls"]["reality"]["short_id"], "abcd");
        assert_eq!(vl["tls"]["insecure"], true);
        assert_eq!(vl["transport"]["type"], "grpc");
        assert_eq!(vl["transport"]["service_name"], "svc");

        let tj = &out[3];
        assert_eq!(tj["type"], "trojan");
        assert_eq!(tj["password"], "tpw");
        assert_eq!(tj["tls"]["server_name"], "front.example.com");
        assert_eq!(tj["transport"]["type"], "ws");
        assert_eq!(tj["transport"]["path"], "/tj");

        let hy = &out[4];
        assert_eq!(hy["type"], HY2_TYPE);
        assert_eq!(hy["password"], "hpw");
        assert_eq!(hy["tls"]["server_name"], "real.example.com");
        assert_eq!(hy["obfs"]["type"], "salamander");
        assert_eq!(hy["obfs"]["password"], "obfs-pw");
        assert_eq!(meta[4]["proto"], HY2_TYPE);

        let tu = &out[5];
        assert_eq!(tu["type"], "tuic");
        assert_eq!(tu["uuid"], "33333333-3333-3333-3333-333333333333");
        assert_eq!(tu["password"], "tupw");
        assert_eq!(tu["tls"]["server_name"], "tu-sni.example.com");
    }

    #[test]
    fn empty_or_invalid_doc_yields_nothing() {
        let (out, meta) = clash_to_outbounds(&Yaml::Null);
        assert!(out.is_empty() && meta.is_empty());
        let doc: Yaml = serde_yaml::from_str("proxies: []").unwrap();
        let (out, meta) = clash_to_outbounds(&doc);
        assert!(out.is_empty() && meta.is_empty());
    }
}
