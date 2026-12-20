//! Clash API 客户端（sing-box 的 experimental.clash_api）。
//!
//! 只用 4 个端点：
//! - GET  /proxies/proxy            → 当前选中节点（`now`）
//! - GET  /connections              → 活动连接
//! - PUT  /proxies/proxy {name}     → 热切换（不重启内核、不断连接）
//! - GET  /proxies/{name}/delay     → 单节点延迟
//! - GET  /traffic                  → 每秒一行的裸 JSON `{"up":N,"down":N}`（**没有** SSE 的
//!   `data:` 前缀，所以不能当标准 SSE 解析，直接按行读 JSON）
//!
//! 密钥来自 runtime/api_secret，只在这里用；`Clash` 的 Debug 打码，别顺手打进日志。

use crate::config::Secret;
use crate::dto::{Connection, ConnectionsPayload, Rates};
use crate::error::{AppError, AppResult};
use futures_util::StreamExt;
use serde_json::Value;
use std::time::Duration;

#[allow(dead_code)] // 只有 delay()/switch() 用，而命令层目前走 CLI（它自己会测速）
pub const DELAY_TEST_URL: &str = "https://www.gstatic.com/generate_204";

#[derive(Clone)]
pub struct Clash {
    base: String,
    secret: Option<Secret>,
    http: reqwest::Client,
    /// 长连接专用：`http` 上的 6 秒总超时对 /traffic 是致命的 —— 它是永不结束的
    /// 推流，每 6 秒必定被 reqwest 掐断一次，前端就只能看到约 14% 的采样。
    stream: reqwest::Client,
}

impl std::fmt::Debug for Clash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clash")
            .field("base", &self.base)
            .field("secret", &self.secret)
            .finish()
    }
}

#[allow(dead_code)] // base/now/selector_all/version/switch/delay 是 Clash API 的完整封装，
                    // 命令层目前只用到 connections/traffic_stream（切换走 CLI 更稳）
impl Clash {
    pub fn new(controller: &str, secret: Option<Secret>) -> AppResult<Self> {
        let base = if controller.starts_with("http://") || controller.starts_with("https://") {
            controller.trim_end_matches('/').to_string()
        } else {
            format!("http://{}", controller.trim_end_matches('/'))
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            // Clash API 只在本机回环上，别走系统代理（否则 system_proxy 开着时会绕出去）。
            .no_proxy()
            .build()
            .map_err(|e| AppError::new("clash_client", format!("创建 HTTP 客户端失败：{e}")))?;
        // 推流客户端只限制「连上」的时间，不限制整个响应体的时间。
        let stream = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .no_proxy()
            .build()
            .map_err(|e| AppError::new("clash_client", format!("创建 HTTP 客户端失败：{e}")))?;
        Ok(Self {
            base,
            secret,
            http,
            stream,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut rb = self.http.request(method, format!("{}{}", self.base, path));
        if let Some(secret) = &self.secret {
            if !secret.is_empty() {
                rb = rb.bearer_auth(secret.expose());
            }
        }
        rb
    }

    async fn get_json(&self, path: &str) -> AppResult<Value> {
        let resp = self
            .req(reqwest::Method::GET, path)
            .send()
            .await
            .map_err(AppError::clash_unreachable)?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(
                AppError::new("clash_unauthorized", "Clash API 鉴权失败（密钥不对）")
                    .hint("proxyctl 重启过的话 api_secret 会变，重新打开窗口即可"),
            );
        }
        if !resp.status().is_success() {
            return Err(AppError::clash_unreachable(format!(
                "HTTP {}",
                resp.status().as_u16()
            )));
        }
        resp.json::<Value>().await.map_err(AppError::from)
    }

    /// 当前选中的节点名。
    pub async fn now(&self) -> AppResult<Option<String>> {
        let v = self.get_json("/proxies/proxy").await?;
        Ok(v.get("now")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string))
    }

    /// selector 里所有可用节点（只含启用中的）。
    pub async fn selector_all(&self) -> AppResult<Vec<String>> {
        let v = self.get_json("/proxies/proxy").await?;
        Ok(v.get("all")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn version(&self) -> AppResult<String> {
        let v = self.get_json("/version").await?;
        Ok(v.get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    /// 热切换：PUT /proxies/proxy。比 `proxyctl switch`（起 CLI 进程）快得多，
    /// 但**不改** nodes.json —— 持久化由调用方决定要不要补 CLI。
    pub async fn switch(&self, name: &str) -> AppResult<()> {
        let resp = self
            .req(reqwest::Method::PUT, "/proxies/proxy")
            .json(&serde_json::json!({ "name": name }))
            .send()
            .await
            .map_err(AppError::clash_unreachable)?;
        if resp.status() == reqwest::StatusCode::NO_CONTENT || resp.status().is_success() {
            return Ok(());
        }
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Err(AppError::new(
            "switch_failed",
            format!("切换失败（HTTP {}）：{}", status.as_u16(), body.trim()),
        )
        .hint("确认节点名在当前 selector 里（停用的节点不会出现）"))
    }

    /// 单节点延迟。不通返回 Ok(None)（前端显示 "—"），不抛错。
    pub async fn delay(&self, name: &str) -> AppResult<Option<i64>> {
        let path = format!(
            "/proxies/{}/delay?timeout=6000&url={}",
            urlencoding::encode(name),
            urlencoding::encode(DELAY_TEST_URL)
        );
        let resp = self
            .req(reqwest::Method::GET, &path)
            .send()
            .await
            .map_err(AppError::clash_unreachable)?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let v = resp.json::<Value>().await.unwrap_or(Value::Null);
        Ok(v.get("delay").and_then(Value::as_i64).filter(|d| *d > 0))
    }

    pub async fn connections(&self) -> AppResult<ConnectionsPayload> {
        let v = self.get_json("/connections").await?;
        Ok(parse_connections(&v))
    }

    /// 断开单条活动连接（DELETE /connections/{id}）。
    pub async fn close_connection(&self, id: &str) -> AppResult<()> {
        let path = format!("/connections/{}", urlencoding::encode(id));
        let resp = self
            .req(reqwest::Method::DELETE, &path)
            .send()
            .await
            .map_err(AppError::clash_unreachable)?;
        if resp.status() == reqwest::StatusCode::NO_CONTENT || resp.status().is_success() {
            return Ok(());
        }
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Err(AppError::new(
            "close_conn_failed",
            format!("断开连接失败（HTTP {}）：{}", status.as_u16(), body.trim()),
        ))
    }

    /// 热切换分流模式（PATCH /configs {"mode": "Rule"|"Global"|"Direct"}）。
    pub async fn set_mode(&self, mode: &str) -> AppResult<String> {
        let resp = self
            .req(reqwest::Method::PATCH, "/configs")
            .json(&serde_json::json!({ "mode": mode }))
            .send()
            .await
            .map_err(AppError::clash_unreachable)?;
        if resp.status() == reqwest::StatusCode::NO_CONTENT || resp.status().is_success() {
            return Ok(mode.to_string());
        }
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Err(AppError::new(
            "mode_failed",
            format!(
                "切换分流模式失败（HTTP {}）：{}",
                status.as_u16(),
                body.trim()
            ),
        ))
    }

    /// 建立 /traffic 长连接。返回按行切好的字节流，由事件循环自己解析。
    pub async fn traffic_stream(
        &self,
    ) -> AppResult<futures_util::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>> {
        let mut rb = self
            .stream
            .request(reqwest::Method::GET, format!("{}/traffic", self.base));
        if let Some(secret) = &self.secret {
            if !secret.is_empty() {
                rb = rb.bearer_auth(secret.expose());
            }
        }
        let resp = rb.send().await.map_err(AppError::clash_unreachable)?;
        if !resp.status().is_success() {
            return Err(AppError::clash_unreachable(format!(
                "HTTP {}",
                resp.status().as_u16()
            )));
        }
        Ok(resp.bytes_stream().boxed())
    }
}

/// 把 /connections 的原始 JSON 转成前端 DTO。
pub fn parse_connections(v: &Value) -> ConnectionsPayload {
    let connections = v
        .get("connections")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(parse_one_connection).collect())
        .unwrap_or_default();
    ConnectionsPayload {
        connections,
        download_total: v.get("downloadTotal").and_then(Value::as_u64).unwrap_or(0),
        upload_total: v.get("uploadTotal").and_then(Value::as_u64).unwrap_or(0),
    }
}

fn parse_one_connection(c: &Value) -> Connection {
    let md = c.get("metadata").cloned().unwrap_or(Value::Null);
    let dest_ip = md
        .get("destinationIP")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let host = md
        .get("host")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| dest_ip.clone());
    Connection {
        id: c
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        host,
        destination_ip: dest_ip,
        destination_port: md
            .get("destinationPort")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<u16>().ok())
            .or_else(|| {
                md.get("destinationPort")
                    .and_then(Value::as_u64)
                    .map(|n| n as u16)
            })
            .unwrap_or(0),
        network: md
            .get("network")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        rule: c
            .get("rule")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        chains: c
            .get("chains")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        upload: c.get("upload").and_then(Value::as_u64).unwrap_or(0),
        download: c.get("download").and_then(Value::as_u64).unwrap_or(0),
        start: c
            .get("start")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        process_path: md
            .get("processPath")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    }
}

/// 解析 /traffic 的一行：`{"up":444,"down":177624}`（累计速率，单位字节/秒）。
pub fn parse_traffic_line(line: &str) -> Option<Rates> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    Some(Rates {
        up: v.get("up").and_then(Value::as_u64).unwrap_or(0),
        down: v.get("down").and_then(Value::as_u64).unwrap_or(0),
    })
}

/// 按行切分流式响应。UTF-8 可能被 chunk 边界切断，所以先攒字节再按 `\n` 切。
#[derive(Debug, Default)]
pub struct LineBuffer {
    buf: Vec<u8>,
}

impl LineBuffer {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        // 防御：万一对方一直不发换行，别把内存吃光。
        if self.buf.len() > 64 * 1024 {
            self.buf.clear();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_parse_host_fallback_and_port_string() {
        let v = serde_json::json!({
            "downloadTotal": 100, "uploadTotal": 20, "memory": 0,
            "connections": [{
                "id": "abc", "chains": ["proxy", "vps-hy2"], "download": 10, "upload": 2,
                "rule": "Match", "start": "2026-10-29T02:00:00Z",
                "metadata": {"destinationIP": "1.2.3.4", "destinationPort": "443",
                             "host": "", "network": "tcp", "processPath": "/Applications/X.app"}
            }]
        });
        let p = parse_connections(&v);
        assert_eq!(p.download_total, 100);
        assert_eq!(p.connections.len(), 1);
        assert_eq!(p.connections[0].host, "1.2.3.4", "host 空要用 IP 兜底");
        assert_eq!(p.connections[0].destination_port, 443);
        assert_eq!(p.connections[0].chains.len(), 2);
    }

    #[test]
    fn traffic_line_parses_bare_json() {
        let r = parse_traffic_line("{\"up\":444,\"down\":177624}").unwrap();
        assert_eq!(r.up, 444);
        assert_eq!(r.down, 177_624);
        assert!(parse_traffic_line("not json").is_none());
    }

    #[test]
    fn line_buffer_handles_split_chunks() {
        let mut lb = LineBuffer::new();
        assert!(lb.push(b"{\"up\":1,\"do").is_empty());
        let lines = lb.push(b"wn\":2}\n{\"up\":3,\"down\":4}\n");
        assert_eq!(lines.len(), 2);
        assert_eq!(parse_traffic_line(&lines[0]).unwrap().down, 2);
        assert_eq!(parse_traffic_line(&lines[1]).unwrap().up, 3);
    }

    #[test]
    fn debug_redacts_secret() {
        let c = Clash::new("127.0.0.1:10813", Some(Secret::new("hunter2"))).unwrap();
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("hunter2"));
        assert!(dbg.contains("127.0.0.1:10813"));
    }

    #[test]
    fn base_url_gets_http_prefix() {
        let c = Clash::new("127.0.0.1:10813", None).unwrap();
        assert_eq!(c.base(), "http://127.0.0.1:10813");
        let c2 = Clash::new("http://127.0.0.1:9090/", None).unwrap();
        assert_eq!(c2.base(), "http://127.0.0.1:9090");
    }
}
