//! Clash API 客户端（reqwest blocking，不走系统代理）。

use crate::config::{api_secret, default_cfg, eff_api_port, load_cfg};
use crate::paths::Paths;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ClashError {
    #[error("HTTP {status}：{body}")]
    Http { status: u16, body: String },
    #[error("{0}")]
    Other(String),
}

impl ClashError {
    pub fn status(&self) -> Option<u16> {
        match self {
            ClashError::Http { status, .. } => Some(*status),
            ClashError::Other(_) => None,
        }
    }
}

fn build_client(timeout_secs: u64) -> Result<reqwest::blocking::Client, ClashError> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| ClashError::Other(e.to_string()))
}

fn resolve_api_port(paths: &Paths, api_port: Option<u16>) -> u16 {
    if let Some(p) = api_port {
        return p;
    }
    let cfg = load_cfg(paths, false).unwrap_or_else(|_| default_cfg());
    eff_api_port(paths, &cfg)
}

fn auth_secret(paths: &Paths, secret: Option<&str>) -> String {
    match secret {
        Some(s) => s.to_string(),
        None => api_secret(paths, false).unwrap_or_default(),
    }
}

/// 构造请求头：Accept + 可选 `Authorization: Bearer <secret>`。
pub fn api_headers(paths: &Paths, secret: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
    let s = auth_secret(paths, secret);
    if !s.is_empty() {
        headers.push(("Authorization".to_string(), format!("Bearer {s}")));
    }
    headers
}

fn apply_headers(
    mut req: reqwest::blocking::RequestBuilder,
    paths: &Paths,
    secret: Option<&str>,
) -> reqwest::blocking::RequestBuilder {
    for (k, v) in api_headers(paths, secret) {
        req = req.header(k, v);
    }
    req
}

fn send(
    paths: &Paths,
    method: reqwest::Method,
    path: &str,
    payload: Option<&Value>,
    api_port: Option<u16>,
    timeout_secs: u64,
    secret: Option<&str>,
) -> Result<(u16, String), ClashError> {
    let port = resolve_api_port(paths, api_port);
    let url = format!("http://127.0.0.1:{port}{path}");
    let client = build_client(timeout_secs)?;
    let mut req = client.request(method, &url);
    if payload.is_some() {
        req = req.header("Content-Type", "application/json");
    }
    req = apply_headers(req, paths, secret);
    if let Some(p) = payload {
        req = req.json(p);
    }
    let resp = req.send().map_err(|e| ClashError::Other(e.to_string()))?;
    let status = resp.status().as_u16();
    let body = resp
        .text()
        .map_err(|e| ClashError::Other(e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(ClashError::Http { status, body });
    }
    Ok((status, body))
}

pub fn api_get(
    paths: &Paths,
    path: &str,
    api_port: Option<u16>,
    timeout_secs: u64,
    secret: Option<&str>,
) -> Result<Value, ClashError> {
    let (_status, body) = send(
        paths,
        reqwest::Method::GET,
        path,
        None,
        api_port,
        timeout_secs,
        secret,
    )?;
    if body.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str::<Value>(&body).map_err(|e| ClashError::Other(e.to_string()))
}

pub fn api_put(
    paths: &Paths,
    path: &str,
    payload: &Value,
    api_port: Option<u16>,
    timeout_secs: u64,
    secret: Option<&str>,
) -> Result<(u16, String), ClashError> {
    send(
        paths,
        reqwest::Method::PUT,
        path,
        Some(payload),
        api_port,
        timeout_secs,
        secret,
    )
}

pub fn api_patch(
    paths: &Paths,
    path: &str,
    payload: &Value,
    api_port: Option<u16>,
    timeout_secs: u64,
    secret: Option<&str>,
) -> Result<(u16, String), ClashError> {
    send(
        paths,
        reqwest::Method::PATCH,
        path,
        Some(payload),
        api_port,
        timeout_secs,
        secret,
    )
}

pub fn api_delete(
    paths: &Paths,
    path: &str,
    api_port: Option<u16>,
    timeout_secs: u64,
    secret: Option<&str>,
) -> Result<(u16, String), ClashError> {
    send(
        paths,
        reqwest::Method::DELETE,
        path,
        None,
        api_port,
        timeout_secs,
        secret,
    )
}

/// 延迟测试：`GET /proxies/{name}/delay`，任何异常返回 None。
pub fn delay_test(
    paths: &Paths,
    name: &str,
    api_port: Option<u16>,
    timeout_secs: u64,
) -> Option<i64> {
    let encoded = urlencoding::encode(name);
    let path = format!(
        "/proxies/{encoded}/delay?timeout={}&url=https://www.gstatic.com/generate_204",
        timeout_secs * 1000
    );
    let data = api_get(paths, &path, api_port, timeout_secs, None).ok()?;
    data.get("delay").and_then(|v| v.as_i64())
}

/// 内核此刻真正在用的节点（`/proxies/proxy` 的 `now`），读不到返回 None。
pub fn live_active(paths: &Paths, cfg: Option<&Value>) -> Option<String> {
    let api_port = cfg.map(|c| eff_api_port(paths, c));
    let d = api_get(paths, "/proxies/proxy", api_port, 4, None).ok()?;
    d.get("now").and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// 从配置中找出 selector `proxy` 的默认出站。
pub fn config_active(conf: &Value) -> String {
    if let Some(outbounds) = conf.get("outbounds").and_then(|v| v.as_array()) {
        for ob in outbounds {
            if ob.get("type").and_then(|v| v.as_str()) == Some("selector")
                && ob.get("tag").and_then(|v| v.as_str()) == Some("proxy")
            {
                return ob
                    .get("default")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
            }
        }
    }
    String::new()
}

pub fn get_proxies_with(
    paths: &Paths,
    api_port: Option<u16>,
    timeout_secs: u64,
) -> Result<Value, ClashError> {
    api_get(paths, "/proxies", api_port, timeout_secs, None)
}

pub fn get_proxies(paths: &Paths) -> Result<Value, ClashError> {
    get_proxies_with(paths, None, 6)
}

/// 切换 selector 当前节点。
pub fn switch_proxy(
    paths: &Paths,
    group: &str,
    target: &str,
    api_port: Option<u16>,
) -> Result<(), ClashError> {
    let path = format!("/proxies/{}", urlencoding::encode(group));
    api_put(paths, &path, &json!({"name": target}), api_port, 6, None).map(|_| ())
}

/// 切换分流模式（Rule / Global / Direct）。
pub fn set_mode(paths: &Paths, mode: &str, api_port: Option<u16>) -> Result<String, ClashError> {
    let canon = match mode.trim().to_lowercase().as_str() {
        "rule" => "Rule",
        "global" => "Global",
        "direct" => "Direct",
        other => {
            return Err(ClashError::Other(format!(
                "未知分流模式：{other}（可选：rule / global / direct）"
            )))
        }
    };
    api_patch(paths, "/configs", &json!({"mode": canon}), api_port, 6, None)?;
    Ok(canon.to_string())
}

pub fn get_connections(
    paths: &Paths,
    api_port: Option<u16>,
) -> Result<Value, ClashError> {
    api_get(paths, "/connections", api_port, 4, None)
}

pub const RELOAD_PROBE_NAME: &str = ".reload-probe.json";

/// 探测内核的 `PUT /configs` 是不是真实现。
/// `Some(true)` 支持、`Some(false)` 空实现、`None` 不可达。
pub fn reload_supported(paths: &Paths, api_port: Option<u16>) -> Option<bool> {
    let probe = paths
        .runtime_dir()
        .join(RELOAD_PROBE_NAME)
        .to_string_lossy()
        .to_string();
    match api_put(
        paths,
        "/configs?force=true",
        &json!({"path": probe}),
        api_port,
        8,
        None,
    ) {
        Err(ClashError::Http { .. }) => Some(true),
        Err(ClashError::Other(_)) => None,
        Ok((status, _)) => Some(!(status == 200 || status == 204)),
    }
}

/// 热重载（探测 + 实际换配置 + 校验效果），返回 (status, detail)。
pub fn hot_reload(paths: &Paths, cfg: &Value, api_port: Option<u16>) -> (String, String) {
    match reload_supported(paths, api_port) {
        Some(false) => return ("noop".to_string(), String::new()),
        None => return ("unreachable".to_string(), String::new()),
        Some(true) => {}
    }
    let payload = json!({"path": paths.config_json().to_string_lossy()});
    match api_put(paths, "/configs?force=true", &payload, api_port, 15, None) {
        Err(ClashError::Http { status, body }) => {
            let body = body.chars().take(200).collect::<String>();
            return ("rejected".to_string(), format!("HTTP {status}：{body}"));
        }
        Err(ClashError::Other(e)) => return ("rejected".to_string(), e),
        Ok((status, _)) => {
            if status != 200 && status != 204 {
                return ("rejected".to_string(), format!("HTTP {status}"));
            }
        }
    }
    match reload_effect_mismatch(paths, cfg, api_port) {
        Some(m) => ("stale".to_string(), m),
        None => ("ok".to_string(), String::new()),
    }
}

/// 检查 `/proxies` 与启用/停用节点是否一致；None 表示一致。
pub fn reload_effect_mismatch(
    paths: &Paths,
    cfg: &Value,
    api_port: Option<u16>,
) -> Option<String> {
    let want: std::collections::BTreeSet<String> = crate::config::enabled_nodes(cfg)
        .iter()
        .filter_map(|n| n.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    let stale: std::collections::BTreeSet<String> = cfg
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|n| crate::config::truthy(n.get("disabled")))
                .filter_map(|n| n.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut last_err = String::new();
    for attempt in 0..3 {
        match get_proxies_with(paths, api_port, 6) {
            Ok(v) => {
                let keys = proxy_names(&v);
                let missing: Vec<String> = want.difference(&keys).cloned().collect();
                let alive: Vec<String> = stale.intersection(&keys).cloned().collect();
                let mut bits = Vec::new();
                if !missing.is_empty() {
                    bits.push(format!("缺少启用节点 {}", missing.join("、")));
                }
                if !alive.is_empty() {
                    bits.push(format!("停用节点还在运行 {}", alive.join("、")));
                }
                return if bits.is_empty() {
                    None
                } else {
                    Some(bits.join("；"))
                };
            }
            Err(e) => {
                last_err = e.to_string();
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(400));
                }
            }
        }
    }
    Some(format!("读不到 /proxies：{last_err}"))
}

fn proxy_names(v: &Value) -> std::collections::BTreeSet<String> {
    v.get("proxies")
        .and_then(|p| p.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_names_unwraps_proxies_object() {
        let v = json!({"proxies": {"proxy": {}, "vps-hy2": {}}});
        let keys = proxy_names(&v);
        assert!(keys.contains("proxy"));
        assert!(keys.contains("vps-hy2"));
        assert!(proxy_names(&json!({})).is_empty());
    }
}
