//! AI 服务可用性探针：经临时 sing-box SOCKS5 端口检测各节点对 OpenAI / Claude /
//! Gemini / Cursor / Copilot 的解锁情况与出口地区。

use anyhow::{anyhow, bail, Context, Result};
use chrono::{Local, SecondsFormat};
use proxyctl_core::clash::api_put;
use proxyctl_core::config::{
    core_path, enabled_nodes, load_cfg, pretty_json, save_cfg, truthy, value_to_i64,
    value_to_string,
};
use proxyctl_core::io_utils::{run_cmd, secure_write};
use proxyctl_core::render::{dns_server_from_url, hosts_entries, render_outbound};
use proxyctl_core::Paths;
use proxyctl_sys::platform::SystemRunner;
use proxyctl_sys::proc::{port_open, running_pid};
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const AI_CHECK_FILE: &str = "ai_check.json";

/// 按固定顺序探测的 AI 服务列表：(key, 显示名, 探测 URL)。
pub const AI_PROBES: [(&str, &str, &str); 5] = [
    ("openai", "OpenAI", "https://api.openai.com/v1/models"),
    ("claude", "Claude", "https://api.anthropic.com/v1/messages"),
    (
        "gemini",
        "Gemini",
        "https://generativelanguage.googleapis.com/v1beta/models",
    ),
    ("cursor", "Cursor", "https://api2.cursor.sh"),
    ("copilot", "Copilot", "https://api.github.com/zen"),
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiServiceStatus {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub http_code: i64,
    #[serde(default)]
    pub latency_ms: i64,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiNodeCheck {
    #[serde(default)]
    pub node: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub exit_ip: String,
    #[serde(default)]
    pub trace_ms: Option<i64>,
    #[serde(default)]
    pub score: u32,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub services: BTreeMap<String, AiServiceStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiCheckReport {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub checked_at: Option<String>,
    #[serde(default)]
    pub recommended: Option<String>,
    #[serde(default)]
    pub bound: Option<String>,
    #[serde(default)]
    pub results: Vec<AiNodeCheck>,
}

/// `proxyctl check-ai` 的参数。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckAiArgs {
    pub nodes: Vec<String>,
    pub auto_bind: bool,
    pub cached: bool,
    pub json: bool,
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// 读取 `runtime/ai_check.json`；文件不存在、损坏或为 JSON null 时返回 None。
pub fn load_ai_check_cache(paths: &Paths) -> Option<Value> {
    let raw = fs::read_to_string(paths.ai_check_cache()).ok()?;
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Null) | Err(_) => None,
        Ok(v) => Some(v),
    }
}

/// 将缓存解析为强类型报告；缺失字段使用默认值。
pub fn load_ai_check_report(paths: &Paths) -> Option<AiCheckReport> {
    let v = load_ai_check_cache(paths)?;
    serde_json::from_value::<AiCheckReport>(v).ok()
}

/// 根据 HTTP 状态码与响应体判断单个 AI 服务是否可用。
pub fn judge_probe(key: &str, code: i64, body: &str) -> (bool, String) {
    let low = body.to_lowercase();
    if code == 0 {
        return (false, "连接超时".to_string());
    }
    if low.contains("unsupported_country")
        || low.contains("not available in your country")
        || code == 451
    {
        return (false, "地区不支持".to_string());
    }
    if code == 403
        && (low.contains("just a moment")
            || low.contains("cf-mitigated")
            || low.contains("challenge")
            || low.contains("cloudflare"))
    {
        return (false, "Cloudflare 风控拦截".to_string());
    }

    match key {
        "openai" => match code {
            200 | 401 => (true, "可用".to_string()),
            403 => (
                false,
                "403 拒绝（可能 IP 风控或地区限制）".to_string(),
            ),
            _ => (false, format!("HTTP {code}")),
        },
        "claude" => match code {
            200 | 400 | 401 | 405 => (true, "可用".to_string()),
            403 => (false, "403 拒绝（可能地区不支持）".to_string()),
            _ => (false, format!("HTTP {code}")),
        },
        "gemini" => match code {
            200 | 400 | 401 | 403 => {
                if low.contains("user location is not supported")
                    || low.contains("failed_precondition")
                {
                    (false, "地区不支持".to_string())
                } else {
                    (true, "可用".to_string())
                }
            }
            _ => (false, format!("HTTP {code}")),
        },
        "cursor" => {
            if (200..500).contains(&code) && code != 403 && code != 451 {
                (true, "可用".to_string())
            } else {
                (false, format!("HTTP {code}"))
            }
        }
        "copilot" => {
            if (code == 200 || code == 401 || code == 403) && !low.contains("rate limit") {
                (true, "可用".to_string())
            } else {
                (code == 200, format!("HTTP {code}"))
            }
        }
        _ => ((200..500).contains(&code), format!("HTTP {code}")),
    }
}

fn build_probe_client(socks_port: u16, timeout: Duration) -> Result<Client, reqwest::Error> {
    let proxy = reqwest::Proxy::all(format!("socks5h://127.0.0.1:{socks_port}"))?;
    // 必须显式 no_proxy()，否则宿主环境代理会排在 SOCKS5 之后，存在泄漏风险。
    Client::builder()
        .no_proxy()
        .proxy(proxy)
        .redirect(Policy::limited(50))
        .timeout(timeout)
        .build()
}

fn fetch_via_client(
    client: Option<&Client>,
    url: &str,
    timeout: Duration,
) -> (i64, String, i64) {
    let start = Instant::now();
    let elapsed_ms = || start.elapsed().as_millis() as i64;
    let Some(client) = client else {
        return (0, String::new(), elapsed_ms());
    };
    let resp = match client.get(url).timeout(timeout).send() {
        Ok(r) => r,
        Err(_) => return (0, String::new(), elapsed_ms()),
    };
    let code = resp.status().as_u16() as i64;
    let bytes = match resp.bytes() {
        Ok(b) => b,
        Err(_) => return (0, String::new(), elapsed_ms()),
    };
    let ms = elapsed_ms();
    let text = String::from_utf8_lossy(&bytes);
    let body: String = text.chars().take(600).collect();
    (code, body, ms)
}

/// 经给定本地 SOCKS5 端口探测单个节点：Cloudflare trace + 5 个 AI 服务。
pub fn probe_single_node(node_name: &str, socks_port: u16) -> AiNodeCheck {
    let client = build_probe_client(socks_port, Duration::from_secs(8)).ok();
    let (code, body, ms) = fetch_via_client(
        client.as_ref(),
        "https://www.cloudflare.com/cdn-cgi/trace",
        Duration::from_secs(7),
    );
    let mut loc = String::new();
    let mut exit_ip = String::new();
    if code == 200 && !body.is_empty() {
        for line in body.lines() {
            if let Some(rest) = line.strip_prefix("loc=") {
                loc = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("ip=") {
                exit_ip = rest.trim().to_string();
            }
        }
    }

    let mut services: BTreeMap<String, AiServiceStatus> = BTreeMap::new();
    let mut passed: u32 = 0;
    for (key, label, url) in AI_PROBES {
        let (c, b, pms) = fetch_via_client(client.as_ref(), url, Duration::from_secs(8));
        let (ok, detail) = judge_probe(key, c, &b);
        if ok {
            passed += 1;
        }
        services.insert(
            key.to_string(),
            AiServiceStatus {
                label: label.to_string(),
                ok,
                http_code: c,
                latency_ms: pms,
                detail,
            },
        );
    }

    AiNodeCheck {
        node: node_name.to_string(),
        country: if loc.is_empty() {
            "?".to_string()
        } else {
            loc
        },
        exit_ip,
        trace_ms: if code == 200 { Some(ms) } else { None },
        score: passed,
        total: AI_PROBES.len() as u32,
        services,
    }
}

/// 自建临时目录（不依赖 tempfile 运行时依赖，0600 权限，Drop 清理）。
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = base.join(format!("{prefix}{}-{}-{}", std::process::id(), nanos, n));
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(e).with_context(|| format!("创建临时目录失败：{}", path.display()))
                }
            }
        }
        bail!("创建临时目录失败：无法生成唯一目录")
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn default_cached_payload() -> Value {
    json!({
        "ok": true,
        "checked_at": null,
        "recommended": null,
        "results": [],
    })
}

/// 执行 check-ai 并返回报告 JSON（不打印）。缓存/自动绑定等副作用与 Python 对齐。
pub fn check_ai_payload(paths: &Paths, args: &CheckAiArgs) -> Result<Value> {
    let mut cfg = load_cfg(paths, false)?;

    if args.cached {
        let cached = load_ai_check_cache(paths)
            .filter(|v| truthy(Some(v)))
            .unwrap_or_else(default_cached_payload);
        return Ok(cached);
    }

    let core = core_path(paths, &cfg);
    if !core.exists() {
        bail!("内核不存在：{}（先跑 proxyctl setup）", core.display());
    }
    let enabled = enabled_nodes(&cfg);
    let wanted = &args.nodes;
    let selected: Vec<&Value> = if wanted.is_empty() {
        enabled
    } else {
        enabled
            .into_iter()
            .filter(|n| {
                n.get("name")
                    .and_then(Value::as_str)
                    .map(|name| wanted.iter().any(|w| w == name))
                    .unwrap_or(false)
            })
            .collect()
    };
    if selected.is_empty() {
        bail!("没有可检测的启用节点");
    }

    // 一次绑定全部监听端口再释放，确保各节点拿到互不相同的本地端口。
    let mut listeners = Vec::with_capacity(selected.len());
    for _ in &selected {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .with_context(|| "分配本地检测端口失败")?;
        listeners.push(listener);
    }
    let mut ports = Vec::with_capacity(listeners.len());
    for listener in &listeners {
        ports.push(
            listener
                .local_addr()
                .with_context(|| "读取本地检测端口失败")?
                .port(),
        );
    }
    drop(listeners);

    let mut inbounds = Vec::with_capacity(selected.len());
    let mut outbounds = Vec::with_capacity(selected.len() + 1);
    let mut rules = Vec::with_capacity(selected.len());
    let mut ordered: Vec<(String, u16)> = Vec::with_capacity(selected.len());
    for (idx, node) in selected.iter().enumerate() {
        let name = node
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("节点缺少名称"))?
            .to_string();
        let port = ports[idx];
        let in_tag = format!("in-{idx}");
        inbounds.push(json!({
            "type": "socks",
            "tag": in_tag.clone(),
            "listen": "127.0.0.1",
            "listen_port": port,
        }));
        outbounds.push(render_outbound(node)?);
        rules.push(json!({
            "inbound": [in_tag],
            "outbound": name.clone(),
        }));
        ordered.push((name, port));
    }
    outbounds.push(json!({"type": "direct", "tag": "direct"}));

    let bootstrap = cfg
        .pointer("/client/bootstrap_dns")
        .and_then(Value::as_str)
        .unwrap_or("");
    let bootstrap_server = dns_server_from_url(bootstrap, "bootstrap", "hosts", None)?;
    let hosts_server = json!({
        "type": "hosts",
        "tag": "hosts",
        "predefined": hosts_entries(&cfg),
    });
    let tmp_cfg = json!({
        "log": {"level": "error"},
        "dns": {
            "servers": [bootstrap_server, hosts_server],
            "final": "bootstrap",
        },
        "inbounds": inbounds,
        "outbounds": outbounds,
        "route": {
            "default_domain_resolver": {"server": "bootstrap"},
            "rules": rules,
            "final": "direct",
        },
    });

    let td = TempDir::new("pc-check-ai-")?;
    let cf = td.path().join("config.json");
    secure_write(&cf, pretty_json(&tmp_cfg).as_bytes())?;

    let core_str = core.to_string_lossy().to_string();
    let cf_str = cf.to_string_lossy().to_string();
    let check_cmd = vec![
        core_str,
        "check".to_string(),
        "-c".to_string(),
        cf_str,
    ];
    let (rc, output) = run_cmd(&check_cmd, 15);
    if rc != 0 {
        bail!(
            "临时检测配置校验失败：{}",
            truncate_chars(&output, 300)
        );
    }

    let log_path = td.path().join("check.log");
    let log_file = File::create(&log_path)
        .with_context(|| format!("创建检测日志失败：{}", log_path.display()))?;
    let log_err = log_file
        .try_clone()
        .with_context(|| "复制检测日志句柄失败")?;
    let child = Command::new(&core)
        .arg("run")
        .arg("-c")
        .arg(&cf)
        .current_dir(td.path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|e| anyhow!("临时检测内核启动失败：{e}"))?;
    let mut guard = ChildGuard::new(child);

    let first_port = ordered.first().map(|(_, p)| *p).unwrap_or(0);
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if port_open(first_port, "127.0.0.1", Duration::from_millis(250)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let (probed, panicked) = std::thread::scope(|scope| {
        let queue = Arc::new(Mutex::new(ordered.clone()));
        let results: Arc<Mutex<Vec<AiNodeCheck>>> = Arc::new(Mutex::new(Vec::new()));
        let max_workers = ordered.len().min(4).max(1);
        let mut handles = Vec::with_capacity(max_workers);
        for _ in 0..max_workers {
            let queue = Arc::clone(&queue);
            let results = Arc::clone(&results);
            handles.push(scope.spawn(move || loop {
                let item = {
                    let mut q = queue.lock().unwrap_or_else(|p| p.into_inner());
                    q.pop()
                };
                let Some((name, port)) = item else {
                    break;
                };
                let res = probe_single_node(&name, port);
                let mut out = results.lock().unwrap_or_else(|p| p.into_inner());
                out.push(res);
            }));
        }
        let mut panicked = false;
        for handle in handles {
            if handle.join().is_err() {
                panicked = true;
            }
        }
        let probed = Arc::try_unwrap(results)
            .map(|m| m.into_inner().unwrap_or_else(|p| p.into_inner()))
            .unwrap_or_default();
        (probed, panicked)
    });
    guard.terminate();
    if panicked {
        bail!("AI 可用性检测线程异常");
    }

    let mut results = probed;
    results.sort_by(|a, b| {
        b.score.cmp(&a.score).then_with(|| {
            let am = a.trace_ms.unwrap_or(999999);
            let bm = b.trace_ms.unwrap_or(999999);
            am.cmp(&bm)
        })
    });
    let recommended = results
        .first()
        .filter(|r| r.score > 0)
        .map(|r| r.node.clone());
    let checked_at = Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    let mut payload = json!({
        "ok": true,
        "checked_at": checked_at,
        "recommended": recommended.clone(),
        "results": results,
    });

    let _ = secure_write(&paths.ai_check_cache(), pretty_json(&payload).as_bytes());

    let mut bound: Option<String> = None;
    if args.auto_bind {
        if let Some(rec) = recommended {
            if !cfg.get("client").map(Value::is_object).unwrap_or(false) {
                cfg["client"] = json!({});
            }
            cfg["client"]["ai_node"] = Value::String(rec.clone());
            save_cfg(paths, &cfg)?;
            bound = Some(rec.clone());
            if running_pid(paths, &SystemRunner).is_some() {
                let _ = api_put(
                    paths,
                    "/proxies/ai",
                    &json!({"name": rec}),
                    None,
                    6,
                    None,
                );
            }
        }
    }
    payload["bound"] = serde_json::to_value(&bound)?;
    Ok(payload)
}

fn print_ai_check(payload: &Value) {
    let checked_at = match payload.get("checked_at") {
        None | Some(Value::Null) => "-".to_string(),
        Some(Value::String(s)) if s.is_empty() => "-".to_string(),
        Some(v) => value_to_string(v),
    };
    println!("\nAI 服务可用性体检（{checked_at}）");
    if let Some(rows) = payload.get("results").and_then(Value::as_array) {
        for row in rows {
            let node = row.get("node").and_then(Value::as_str).unwrap_or("");
            let country = row
                .get("country")
                .and_then(Value::as_str)
                .unwrap_or("?");
            let ms = match row.get("trace_ms") {
                None | Some(Value::Null) => "—".to_string(),
                Some(v) => format!("{}ms", value_to_string(v)),
            };
            let score = row.get("score").and_then(value_to_i64).unwrap_or(0);
            let total = row.get("total").and_then(value_to_i64).unwrap_or(0);
            let svcs = row.get("services");
            let mut tags = Vec::new();
            for (key, _label, _url) in AI_PROBES {
                let svc = svcs.and_then(|m| m.get(key));
                let ok = svc
                    .and_then(|s| s.get("ok"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let label = svc
                    .and_then(|s| s.get("label"))
                    .and_then(Value::as_str)
                    .unwrap_or(key);
                let mark = if ok { "✓" } else { "✗" };
                tags.push(format!("{label} {mark}"));
            }
            println!(
                "  {:<14} [{:>2}] {:>6}  ({}/{})  {}",
                node,
                country,
                ms,
                score,
                total,
                tags.join("  ")
            );
        }
    }
    if let Some(rec) = payload
        .get("recommended")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        println!(
            "· 推荐用于 AI 分组：{}（绑定：proxyctl switch {} --group ai）",
            rec, rec
        );
    }
}

/// `proxyctl check-ai`：缓存模式或临时 sing-box 实测，输出对齐 AiCheckReport。
pub fn cmd_check_ai(paths: &Paths, args: &CheckAiArgs) -> i32 {
    match check_ai_payload(paths, args) {
        Ok(payload) => {
            if args.json {
                match serde_json::to_string(&payload) {
                    Ok(line) => println!("{line}"),
                    Err(e) => {
                        eprintln!("✘ {e}");
                        return 1;
                    }
                }
            } else if args.cached {
                let has_results = payload
                    .get("results")
                    .and_then(Value::as_array)
                    .map(|a| !a.is_empty())
                    .unwrap_or(false);
                if !has_results {
                    println!("· 还没有 AI 可用性检测缓存，跑一次：proxyctl check-ai");
                } else {
                    print_ai_check(&payload);
                }
            } else {
                print_ai_check(&payload);
                if let Some(bound) = payload
                    .get("bound")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    println!("✔ 已将推荐节点 {bound} 绑定到 AI 策略组");
                }
            }
            0
        }
        Err(e) => {
            eprintln!("✘ {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proxyctl_core::config::{default_cfg, save_cfg};
    use serde_json::json;

    fn setup_paths() -> (tempfile::TempDir, Paths) {
        let td = tempfile::tempdir().unwrap();
        let paths = Paths::new(td.path());
        save_cfg(&paths, &default_cfg()).unwrap();
        (td, paths)
    }

    #[test]
    fn judge_probe_matches_python_rules() {
        assert_eq!(judge_probe("openai", 0, ""), (false, "连接超时".into()));
        assert_eq!(
            judge_probe("openai", 403, "{\"error\":\"Unsupported_Country\"}"),
            (false, "地区不支持".into())
        );
        assert_eq!(
            judge_probe("claude", 400, "This model is not available in your country"),
            (false, "地区不支持".into())
        );
        assert_eq!(
            judge_probe("cursor", 451, "blocked"),
            (false, "地区不支持".into())
        );
        assert_eq!(
            judge_probe("openai", 403, "<title>Just a moment...</title>"),
            (false, "Cloudflare 风控拦截".into())
        );
        assert_eq!(
            judge_probe("openai", 403, "cf-mitigated: challenge"),
            (false, "Cloudflare 风控拦截".into())
        );

        assert_eq!(judge_probe("openai", 200, ""), (true, "可用".into()));
        assert_eq!(judge_probe("openai", 401, "invalid key"), (true, "可用".into()));
        assert_eq!(
            judge_probe("openai", 403, "forbidden"),
            (false, "403 拒绝（可能 IP 风控或地区限制）".into())
        );
        assert_eq!(judge_probe("openai", 500, ""), (false, "HTTP 500".into()));

        for code in [200, 400, 401, 405] {
            assert_eq!(judge_probe("claude", code, ""), (true, "可用".into()));
        }
        assert_eq!(
            judge_probe("claude", 403, "forbidden"),
            (false, "403 拒绝（可能地区不支持）".into())
        );
        assert_eq!(judge_probe("claude", 429, ""), (false, "HTTP 429".into()));

        assert_eq!(judge_probe("gemini", 403, "ok"), (true, "可用".into()));
        assert_eq!(
            judge_probe("gemini", 403, "User location is not supported"),
            (false, "地区不支持".into())
        );
        assert_eq!(
            judge_probe("gemini", 400, "FAILED_PRECONDITION"),
            (false, "地区不支持".into())
        );
        assert_eq!(judge_probe("gemini", 404, ""), (false, "HTTP 404".into()));

        assert_eq!(judge_probe("cursor", 302, ""), (true, "可用".into()));
        assert_eq!(judge_probe("cursor", 403, ""), (false, "HTTP 403".into()));
        assert_eq!(judge_probe("cursor", 500, ""), (false, "HTTP 500".into()));

        assert_eq!(judge_probe("copilot", 200, "zen"), (true, "可用".into()));
        assert_eq!(judge_probe("copilot", 401, ""), (true, "可用".into()));
        assert_eq!(judge_probe("copilot", 403, ""), (true, "可用".into()));
        assert_eq!(
            judge_probe("copilot", 200, "API rate limit exceeded"),
            (true, "HTTP 200".into())
        );
        assert_eq!(judge_probe("copilot", 500, ""), (false, "HTTP 500".into()));

        assert_eq!(judge_probe("unknown", 404, ""), (true, "HTTP 404".into()));
        assert_eq!(judge_probe("unknown", 503, ""), (false, "HTTP 503".into()));
    }

    #[test]
    fn load_ai_check_cache_handles_missing_invalid_and_valid() {
        let (_td, paths) = setup_paths();
        assert!(load_ai_check_cache(&paths).is_none());

        fs::create_dir_all(paths.runtime_dir()).unwrap();
        fs::write(paths.ai_check_cache(), b"not json").unwrap();
        assert!(load_ai_check_cache(&paths).is_none());

        fs::write(paths.ai_check_cache(), b"null").unwrap();
        assert!(load_ai_check_cache(&paths).is_none());

        let report = json!({
            "ok": true,
            "checked_at": "2026-12-20T12:00:00+08:00",
            "recommended": "node-a",
            "results": [
                {
                    "node": "node-a",
                    "country": "JP",
                    "exit_ip": "203.0.113.1",
                    "trace_ms": 123,
                    "score": 5,
                    "total": 5,
                    "services": {
                        "openai": {
                            "label": "OpenAI",
                            "ok": true,
                            "http_code": 401,
                            "latency_ms": 80,
                            "detail": "可用"
                        }
                    }
                }
            ]
        });
        fs::write(
            paths.ai_check_cache(),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();

        let cached = load_ai_check_cache(&paths).unwrap();
        assert_eq!(cached["recommended"], "node-a");
        assert_eq!(cached["results"][0]["country"], "JP");

        // 强类型解析：缺少 bound 字段时使用默认 None。
        let typed = load_ai_check_report(&paths).unwrap();
        assert!(typed.ok);
        assert_eq!(typed.recommended.as_deref(), Some("node-a"));
        assert_eq!(typed.bound, None);
        assert_eq!(typed.results.len(), 1);
        assert_eq!(typed.results[0].node, "node-a");
        assert_eq!(typed.results[0].trace_ms, Some(123));
        assert_eq!(typed.results[0].services["openai"].detail, "可用");
    }

    #[test]
    fn cached_payload_and_missing_core_error() {
        let (_td, paths) = setup_paths();

        let args = CheckAiArgs {
            cached: true,
            json: true,
            ..Default::default()
        };
        let default_payload = check_ai_payload(&paths, &args).unwrap();
        assert_eq!(default_payload["ok"], true);
        assert!(default_payload["checked_at"].is_null());
        assert!(default_payload["recommended"].is_null());
        assert_eq!(default_payload["results"], json!([]));
        assert_eq!(cmd_check_ai(&paths, &args), 0);

        fs::create_dir_all(paths.runtime_dir()).unwrap();
        let cached = json!({
            "ok": true,
            "checked_at": "2026-12-20T12:00:00+08:00",
            "recommended": "node-a",
            "bound": null,
            "results": []
        });
        fs::write(paths.ai_check_cache(), serde_json::to_vec(&cached).unwrap()).unwrap();
        let payload = check_ai_payload(&paths, &args).unwrap();
        assert_eq!(payload, cached);

        // 非缓存模式在临时根目录找不到内核时，直接报错且不会启动任何进程。
        let live_args = CheckAiArgs::default();
        let err = check_ai_payload(&paths, &live_args).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("内核不存在："));
        assert!(msg.contains("先跑 proxyctl setup"));
        assert_eq!(cmd_check_ai(&paths, &live_args), 1);
    }

    #[test]
    fn report_serialization_matches_ai_check_report_shape() {
        let mut services = BTreeMap::new();
        services.insert(
            "openai".to_string(),
            AiServiceStatus {
                label: "OpenAI".to_string(),
                ok: true,
                http_code: 200,
                latency_ms: 42,
                detail: "可用".to_string(),
            },
        );
        let report = AiCheckReport {
            ok: true,
            checked_at: Some("2026-12-20T12:00:00+08:00".to_string()),
            recommended: Some("n1".to_string()),
            bound: None,
            results: vec![AiNodeCheck {
                node: "n1".to_string(),
                country: "US".to_string(),
                exit_ip: "198.51.100.1".to_string(),
                trace_ms: Some(100),
                score: 1,
                total: 5,
                services,
            }],
        };
        let v = serde_json::to_value(&report).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["checked_at"], "2026-12-20T12:00:00+08:00");
        assert_eq!(v["recommended"], "n1");
        assert!(v.get("bound").is_some());
        let row = &v["results"][0];
        assert_eq!(row["node"], "n1");
        assert_eq!(row["country"], "US");
        assert_eq!(row["exit_ip"], "198.51.100.1");
        assert_eq!(row["trace_ms"], 100);
        assert_eq!(row["score"], 1);
        assert_eq!(row["total"], 5);
        let svc = &row["services"]["openai"];
        assert_eq!(svc["label"], "OpenAI");
        assert_eq!(svc["ok"], true);
        assert_eq!(svc["http_code"], 200);
        assert_eq!(svc["latency_ms"], 42);
        assert_eq!(svc["detail"], "可用");
    }
}
