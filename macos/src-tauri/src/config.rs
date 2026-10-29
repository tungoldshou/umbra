//! 本地状态文件读取：仓库根探测、nodes.json、runtime/config.json、Clash API 密钥。
//!
//! 安全约束（重要）：
//! - nodes.json 里有 password/uuid/public_key，这里**只声明需要的字段**，
//!   serde 默认忽略未知字段 → 敏感字段连内存都不进，更不会序列化回前端。
//! - Clash API secret 用 `Secret` 包一层：Debug 打码、不实现 Serialize，
//!   防止哪天顺手把它塞进某个 DTO 或日志里。

use crate::dto::{Node, NodeList};
use crate::error::{AppError, AppResult};
use serde::Deserialize;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- 路径

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn cli(&self) -> PathBuf {
        self.root.join("proxyctl")
    }
    pub fn nodes_json(&self) -> PathBuf {
        self.root.join("nodes.json")
    }
    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join("runtime")
    }
    pub fn runtime_config(&self) -> PathBuf {
        self.runtime_dir().join("config.json")
    }
    pub fn api_secret(&self) -> PathBuf {
        self.runtime_dir().join("api_secret")
    }
    pub fn singbox_log(&self) -> PathBuf {
        self.runtime_dir().join("sing-box.log")
    }
    /// 这个目录像不像 proxyctl 仓库根。
    ///
    /// 只看「proxyctl 文件存在」不够：`~/.local/bin/proxyctl` 常常是个几十字节的
    /// 转发脚本（exec python3 ...），把它当根会导致所有命令都跑错地方。
    /// 真正的 CLI 是 170KB+ 的单文件 Python 脚本，所以用文件大小兜底。
    pub fn looks_like_root(&self) -> bool {
        const MIN_CLI_BYTES: u64 = 4096;
        std::fs::metadata(self.cli())
            .map(|m| m.is_file() && m.len() >= MIN_CLI_BYTES)
            .unwrap_or(false)
    }
}

/// 探测 proxyctl 仓库根。顺序：显式设置 → 环境变量 → PATH 里的 proxyctl → 常见位置。
///
/// 为什么要 PATH：用户可能把 proxyctl 软链到 /usr/local/bin，真实仓库在别处，
/// 所以必须 canonicalize 后取父目录。
pub fn detect_root(hint: Option<&str>) -> AppResult<Paths> {
    let mut tried: Vec<String> = Vec::new();

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(h));
    }
    if let Ok(env) = std::env::var("PROXYCTL_ROOT") {
        if !env.trim().is_empty() {
            candidates.push(PathBuf::from(env));
        }
    }
    if let Some(p) = which_proxyctl() {
        candidates.push(p);
    }
    for dir in default_roots() {
        candidates.push(dir);
    }

    for cand in candidates {
        let p = Paths::new(cand.clone());
        if p.looks_like_root() {
            return Ok(Paths::new(canonical_or_self(&cand)));
        }
        tried.push(cand.display().to_string());
    }

    Err(
        AppError::new("cli_missing", "找不到 proxyctl 仓库目录".to_string()).hint(
            if tried.is_empty() {
                "在「设置 → 通用」里指定 proxyctl 所在目录".to_string()
            } else {
                format!(
                    "试过这些位置：{}；在「设置 → 通用」里手动指定",
                    tried.join("、")
                )
            },
        ),
    )
}

/// PATH 里找 proxyctl，解析软链后返回它所在的仓库目录。
fn which_proxyctl() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join("proxyctl");
        if cand.is_file() {
            // /usr/local/bin/proxyctl -> ~/Projects/proxyctl/proxyctl
            let real = canonical_or_self(&cand);
            return real.parent().map(|p| p.to_path_buf()).or(Some(dir));
        }
    }
    None
}

fn default_roots() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(home) = dirs::home_dir() {
        v.push(home.join("Projects/proxyctl"));
        v.push(home.join("proxyctl"));
        v.push(home.join(".proxyctl"));
    }
    v.push(PathBuf::from("/usr/local/lib/proxyctl"));
    v.push(PathBuf::from("/opt/homebrew/opt/proxyctl"));
    v.push(PathBuf::from("/opt/proxyctl"));
    v
}

fn canonical_or_self(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

// ---------------------------------------------------------------- nodes.json

#[derive(Debug, Clone, Deserialize, Default)]
#[allow(dead_code)] // block_ipv6 目前只用于展示，保留字段以对齐 nodes.json schema
pub struct TunCfg {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub dns_addr: String,
    #[serde(default)]
    pub block_ipv6: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)] // listen/system_proxy/域名名单暂时不参与计算，保留以对齐 schema
pub struct ClientCfg {
    #[serde(default = "default_mixed_port")]
    pub mixed_port: u16,
    #[serde(default = "default_api_port")]
    pub api_port: u16,
    #[serde(default)]
    pub listen: String,
    #[serde(default)]
    pub system_proxy: bool,
    #[serde(default)]
    pub ad_block: bool,
    #[serde(default)]
    pub block_quic: bool,
    /// 三个 DNS 上游：bootstrap 只用来解析 DoH 域名，direct 给国内直连，remote 给代理流量。
    /// 都是 DoH URL 或 IP，前端 Overview/Settings 直接展示。
    #[serde(default)]
    pub bootstrap_dns: String,
    #[serde(default)]
    pub direct_dns: String,
    #[serde(default)]
    pub remote_dns: String,
    #[serde(default)]
    pub direct_domains: Vec<String>,
    #[serde(default)]
    pub proxy_domains: Vec<String>,
    #[serde(default)]
    pub tun: TunCfg,
}

fn default_mixed_port() -> u16 {
    10808
}
fn default_api_port() -> u16 {
    10813
}

impl ClientCfg {
    /// 当前生效的 DNS 上游（remote → direct → bootstrap，去重去空）。
    ///
    /// 顺序有讲究：remote 是绝大多数域名实际用的那个，放最前面。
    pub fn dns_servers(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for s in [&self.remote_dns, &self.direct_dns, &self.bootstrap_dns] {
            let t = s.trim();
            if !t.is_empty() && !out.iter().any(|x| x == t) {
                out.push(t.to_string());
            }
        }
        out
    }
}

impl Default for ClientCfg {
    fn default() -> Self {
        Self {
            mixed_port: default_mixed_port(),
            api_port: default_api_port(),
            listen: "127.0.0.1".into(),
            system_proxy: true,
            ad_block: false,
            block_quic: false,
            bootstrap_dns: String::new(),
            direct_dns: String::new(),
            remote_dns: String::new(),
            direct_domains: Vec::new(),
            proxy_domains: Vec::new(),
            tun: TunCfg::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct NodeCfg {
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub remark: Option<String>,
    #[serde(default)]
    pub disabled: Option<bool>,
    #[serde(default)]
    pub up_mbps: Option<f64>,
    #[serde(default)]
    pub down_mbps: Option<f64>,
    // 故意不声明 password/uuid/public_key：不读、不存、不返回。
}

#[derive(Debug, Clone, Deserialize, Default)]
#[allow(dead_code)] // prefer 是 CLI 的备用节点偏好，前端暂不展示
pub struct NodesFile {
    #[serde(default)]
    pub client: ClientCfg,
    #[serde(default)]
    pub nodes: Vec<NodeCfg>,
    #[serde(default)]
    pub active: Option<String>,
    #[serde(default)]
    pub prefer: Vec<String>,
}

impl NodesFile {
    pub fn load(path: &Path) -> AppResult<Self> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| AppError::io(&format!("读取 {}", path.display()), e))?;
        serde_json::from_str(&raw).map_err(|e| {
            AppError::parse("nodes.json", format!("{}（文件：{}）", e, path.display()))
        })
    }

    /// 转成前端要的 NodeList。disabled=null → false（CLI 里 disabled 只写 true 或 null）。
    pub fn to_node_list(&self) -> NodeList {
        NodeList {
            active: self.active.clone(),
            nodes: self
                .nodes
                .iter()
                .map(|n| Node {
                    name: n.name.clone(),
                    kind: if n.kind.is_empty() {
                        "unknown".into()
                    } else {
                        n.kind.clone()
                    },
                    server: n.server.clone(),
                    port: n.port,
                    disabled: n.disabled.unwrap_or(false),
                    up_mbps: n.up_mbps,
                    down_mbps: n.down_mbps,
                    remark: n.remark.clone().unwrap_or_default(),
                })
                .collect(),
        }
    }

    pub fn find(&self, name: &str) -> Option<&NodeCfg> {
        self.nodes.iter().find(|n| n.name == name)
    }

    /// "38.244.19.92:20000" 这种 server:port，Snapshot.active_server 用。
    pub fn server_of(&self, name: &str) -> Option<String> {
        self.find(name).map(|n| format!("{}:{}", n.server, n.port))
    }

    pub fn kind_of(&self, name: &str) -> Option<String> {
        self.find(name).map(|n| n.kind.clone())
    }
}

// ---------------------------------------------------------------- runtime/config.json

#[derive(Debug, Clone, Deserialize, Default)]
#[allow(dead_code)] // tag/listen/listen_port 是 config.json 的 schema，保留便于排查
pub struct Inbound {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub listen: Option<String>,
    #[serde(default)]
    pub listen_port: Option<u16>,
    #[serde(default)]
    pub interface_name: Option<String>,
    #[serde(default)]
    pub address: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ClashApiCfg {
    #[serde(default)]
    pub external_controller: Option<String>,
    #[serde(default)]
    pub secret: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ExperimentalCfg {
    #[serde(default)]
    pub clash_api: Option<ClashApiCfg>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[allow(dead_code)] // 只读 clash_api / tun 两类信息，其余字段保留以便排查
pub struct RuntimeConfig {
    #[serde(default)]
    pub inbounds: Vec<Inbound>,
    #[serde(default)]
    pub experimental: ExperimentalCfg,
}

impl RuntimeConfig {
    pub fn load(path: &Path) -> AppResult<Self> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| AppError::io(&format!("读取 {}", path.display()), e))?;
        serde_json::from_str(&raw)
            .map_err(|e| AppError::parse("runtime/config.json", e.to_string()))
    }

    pub fn controller(&self) -> Option<String> {
        self.experimental
            .clash_api
            .as_ref()
            .and_then(|c| c.external_controller.clone())
            .filter(|s| !s.is_empty())
    }

    pub fn inline_secret(&self) -> Option<String> {
        self.experimental
            .clash_api
            .as_ref()
            .and_then(|c| c.secret.clone())
            .filter(|s| !s.is_empty())
    }

    pub fn tun_iface(&self) -> Option<String> {
        self.inbounds
            .iter()
            .find(|i| i.kind == "tun")
            .and_then(|i| i.interface_name.clone())
    }

    /// mixed 入站端口（真正在跑的配置里的值，比 nodes.json 更权威）。
    pub fn mixed_port(&self) -> Option<u16> {
        self.inbounds
            .iter()
            .find(|i| i.kind == "mixed")
            .and_then(|i| i.listen_port)
    }
}

// ---------------------------------------------------------------- 密钥

/// Clash API 密钥。故意不实现 Serialize / 不派发 Debug 明文。
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Secret(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// 读 Clash API 密钥：优先 runtime/api_secret（proxyctl 每次启动生成的 32 字符），
/// 其次 runtime/config.json 里内联的 secret。
pub fn load_secret(paths: &Paths) -> Option<Secret> {
    if let Ok(raw) = std::fs::read_to_string(paths.api_secret()) {
        let s = raw.trim();
        if !s.is_empty() {
            return Some(Secret::new(s));
        }
    }
    let cfg = RuntimeConfig::load(&paths.runtime_config()).ok()?;
    cfg.inline_secret().map(Secret::new)
}

/// Clash API 地址：优先 runtime/config.json 的 external_controller，其次用 nodes.json 的 api_port。
pub fn clash_controller(paths: &Paths, fallback_port: u16) -> String {
    if let Ok(cfg) = RuntimeConfig::load(&paths.runtime_config()) {
        if let Some(c) = cfg.controller() {
            return c;
        }
    }
    format!("127.0.0.1:{fallback_port}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tmp(name: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pc-cfg-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("f.json");
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn nodes_file_never_parses_secrets() {
        let body = r#"{
            "client": {"mixed_port": 10808, "api_port": 10813, "tun": {"enabled": true, "dns_addr": "172.19.0.2"}},
            "nodes": [{"name": "n1", "type": "hysteria2", "server": "1.2.3.4", "port": 20000,
                       "password": "SUPER-SECRET", "uuid": "deadbeef", "public_key": "pk",
                       "disabled": null, "up_mbps": 75}],
            "active": "n1"
        }"#;
        let p = write_tmp("nodes", body);
        let nf = NodesFile::load(&p).unwrap();
        let list = nf.to_node_list();
        let json = serde_json::to_string(&list).unwrap();
        assert!(!json.contains("SUPER-SECRET"), "密码不能出现在序列化结果里");
        assert!(!json.contains("deadbeef"));
        assert!(!json.contains("public_key"));
        assert!(!list.nodes[0].disabled, "null disabled 要变 false");
        assert_eq!(list.nodes[0].up_mbps, Some(75.0));
        assert_eq!(list.active.as_deref(), Some("n1"));
        std::fs::remove_dir_all(p.parent().unwrap()).ok();
    }

    #[test]
    fn runtime_config_reads_controller_and_iface() {
        let body = r#"{
            "inbounds": [
                {"type": "mixed", "listen": "127.0.0.1", "listen_port": 10808},
                {"type": "tun", "tag": "tun-in", "interface_name": "utun9", "address": ["172.19.0.1/30"]}
            ],
            "experimental": {"clash_api": {"external_controller": "127.0.0.1:10813", "secret": "abc"}}
        }"#;
        let p = write_tmp("runtime", body);
        let cfg = RuntimeConfig::load(&p).unwrap();
        assert_eq!(cfg.controller().as_deref(), Some("127.0.0.1:10813"));
        assert_eq!(cfg.tun_iface().as_deref(), Some("utun9"));
        assert_eq!(cfg.mixed_port(), Some(10808));
        assert_eq!(cfg.inline_secret().as_deref(), Some("abc"));
        std::fs::remove_dir_all(p.parent().unwrap()).ok();
    }

    #[test]
    fn secret_debug_is_redacted() {
        let s = Secret::new("hunter2");
        assert_eq!(format!("{s:?}"), "Secret(***)");
        assert_eq!(s.expose(), "hunter2");
    }

    #[test]
    fn detect_root_prefers_hint() {
        let dir = std::env::temp_dir().join(format!("pc-root-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 假 CLI 必须够大：looks_like_root 用文件大小挡掉 ~/.local/bin 那种转发脚本
        let fake = format!("#!/usr/bin/env python3\n# {}\n", "x".repeat(5000));
        std::fs::write(dir.join("proxyctl"), fake).unwrap();
        let paths = detect_root(Some(dir.to_str().unwrap())).unwrap();
        assert_eq!(paths.cli(), paths.root.join("proxyctl"));
        assert!(paths.looks_like_root());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn invalid_hint_never_becomes_the_root() {
        // 机器上可能装着真仓库，此时 detect_root 会正常回退到它；关键是不能把
        // 无效 hint 原样当成根返回。
        match detect_root(Some("/nonexistent/proxyctl-dir")) {
            Ok(p) => assert_ne!(p.root, PathBuf::from("/nonexistent/proxyctl-dir")),
            Err(e) => {
                assert_eq!(e.code, "cli_missing");
                assert!(e.hint.is_some());
            }
        }
    }

    #[test]
    fn tiny_shim_is_not_a_root() {
        let dir = std::env::temp_dir().join(format!("pc-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("proxyctl"),
            "#!/bin/sh\nexec python3 /real/proxyctl \"$@\"\n",
        )
        .unwrap();
        assert!(
            !Paths::new(dir.clone()).looks_like_root(),
            "转发脚本不算仓库根"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn clash_controller_falls_back_to_port() {
        let dir = std::env::temp_dir().join(format!("pc-ctrl-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("runtime")).unwrap();
        let paths = Paths::new(dir.clone());
        assert_eq!(clash_controller(&paths, 10813), "127.0.0.1:10813");
        std::fs::remove_dir_all(&dir).ok();
    }
}
