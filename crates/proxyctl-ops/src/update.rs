//! 自更新：检查/安装新版本，校验 `.sha256` 与 `MANIFEST.json`，升级前快照，健康检查失败自动回滚。
//!
//! 只替换程序本体，绝不覆盖 `nodes.json` / `subs.json` / `runtime/` / `backups/`。

use crate::backup::{snapshot_create, snapshot_restore};
use crate::util::{die, err_msg, info, json_line, json_pretty, ok, out, warn};
use chrono::Local;
use flate2::read::GzDecoder;
use proxyctl_core::apply;
use proxyctl_core::clash;
use proxyctl_core::config;
use proxyctl_core::io_utils::{run_cmd, secure_write, sha256_bytes};
use proxyctl_core::Paths;
use proxyctl_sys::platform::{current_euid, platform_arch, platform_os, SystemRunner};
use proxyctl_sys::proc;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tar::Archive;

pub const DEFAULT_UPDATE_SOURCE: &str = "https://github.com/zc/proxyctl/releases/latest/download";
const PROTECTED_PREFIXES: &[&str] = &["nodes.json", "subs.json", "runtime", "backups"];

#[derive(Debug, Clone, Default)]
pub struct UpdateArgs {
    pub check: bool,
    pub auto_mode: bool,
    pub version: Option<String>,
    pub source: Option<String>,
    pub force: bool,
    pub no_restart: bool,
    pub json: bool,
}

/// 兼容 `update_source(paths, &args)`、`update_source(paths, Some(&args))` 与 `update_source(paths, None)`。
pub enum UpdateArgRef<'a> {
    Args(&'a UpdateArgs),
    None,
}

impl<'a> From<&'a UpdateArgs> for UpdateArgRef<'a> {
    fn from(a: &'a UpdateArgs) -> Self {
        UpdateArgRef::Args(a)
    }
}

impl<'a> From<Option<&'a UpdateArgs>> for UpdateArgRef<'a> {
    fn from(o: Option<&'a UpdateArgs>) -> Self {
        match o {
            Some(a) => UpdateArgRef::Args(a),
            None => UpdateArgRef::None,
        }
    }
}

impl UpdateArgRef<'_> {
    fn source(&self) -> Option<&str> {
        match self {
            UpdateArgRef::Args(a) => a.source.as_deref().filter(|s| !s.is_empty()),
            UpdateArgRef::None => None,
        }
    }
}

fn is_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

pub fn join_source(base: &str, name: &str) -> String {
    if is_url(base) {
        format!("{}/{}", base.trim_end_matches('/'), name)
    } else {
        Path::new(base).join(name).to_string_lossy().to_string()
    }
}

fn http_client(timeout_secs: u64, url: &str) -> Result<reqwest::blocking::Client, String> {
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(format!("proxyctl/{}", proxyctl_core::VERSION));
    if let Ok(u) = url::Url::parse(url) {
        if matches!(u.host_str(), Some("localhost") | Some("127.0.0.1") | Some("::1")) {
            builder = builder.no_proxy();
        }
    }
    builder.build().map_err(|e| e.to_string())
}

/// 发布源优先级：`--source` > 环境变量 > `nodes.json` 里的 `update.source` > 默认。
pub fn update_source<'a, A: Into<UpdateArgRef<'a>>>(paths: &Paths, args: A) -> String {
    let arg = args.into();
    if let Some(s) = arg.source() {
        return s.to_string();
    }
    if let Ok(env) = std::env::var("PROXYCTL_UPDATE_SOURCE") {
        let env = env.trim();
        if !env.is_empty() {
            return env.to_string();
        }
    }
    if let Some(cfg) = config::try_load_cfg(paths) {
        if let Some(src) = cfg
            .get("update")
            .and_then(|u| u.get("source"))
            .and_then(|v| v.as_str())
        {
            let src = src.trim();
            if !src.is_empty() {
                return src.to_string();
            }
        }
    }
    DEFAULT_UPDATE_SOURCE.to_string()
}

/// 从发布源读一个小文本文件（`latest.txt` / `.sha256`）。
fn read_source(base: &str, name: &str, timeout_secs: u64) -> Result<String, String> {
    let joined = join_source(base, name);
    if is_url(&joined) {
        let client = http_client(timeout_secs, &joined)?;
        let resp = client.get(&joined).send().map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status().as_u16()));
        }
        let text = resp.text().map_err(|e| e.to_string())?;
        Ok(text.trim().to_string())
    } else {
        let p = Path::new(&joined);
        if !p.exists() {
            return Err(format!("发布源里没有 {name}"));
        }
        let text = fs::read_to_string(p).map_err(|e| e.to_string())?;
        Ok(text.trim().to_string())
    }
}

fn stream_to_hash<R: Read>(mut r: R, dest: &Path) -> Result<String, String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut f = File::create(dest).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = r.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 把归档下到 dest，返回 sha256。
fn download_source(base: &str, name: &str, dest: &Path, timeout_secs: u64) -> Result<String, String> {
    let joined = join_source(base, name);
    if is_url(&joined) {
        let client = http_client(timeout_secs, &joined)?;
        let resp = client.get(&joined).send().map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status().as_u16()));
        }
        stream_to_hash(resp, dest)
    } else {
        let src = Path::new(&joined);
        if !src.exists() {
            return Err(format!("发布源里没有 {name}"));
        }
        let f = File::open(src).map_err(|e| e.to_string())?;
        stream_to_hash(f, dest)
    }
}

/// 问发布源当前最新版本号；源不可用返回空串。
pub fn update_latest_version(source: &str) -> String {
    match read_source(source, "latest.txt", 15) {
        Ok(text) => text.split_whitespace().next().unwrap_or("").to_string(),
        Err(_) => String::new(),
    }
}

/// `'0.2.1' → (0, 2, 1, 0)`，非数字段按 0 处理。
pub fn ver_tuple(s: &str) -> (u64, u64, u64, u64) {
    let s = s.trim().trim_start_matches('v');
    let mut out = [0u64; 4];
    for (i, seg) in s
        .split(|c| c == '.' || c == '-' || c == '+')
        .take(4)
        .enumerate()
    {
        let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
        out[i] = digits.parse().unwrap_or(0);
    }
    (out[0], out[1], out[2], out[3])
}

pub fn ver_newer(a: &str, b: &str) -> bool {
    ver_tuple(a) > ver_tuple(b)
}

pub fn artifact_name(ver: &str) -> String {
    format!(
        "proxyctl-{ver}-{}-{}.tar.gz",
        platform_os(),
        platform_arch()
    )
}

fn update_log(paths: &Paths, msg: &str) {
    let p = paths.update_log_file();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let line = format!("{}  {}\n", Local::now().format("%Y-%m-%d %H:%M:%S"), msg);
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&p)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

#[allow(dead_code)]
fn update_state_load(paths: &Paths) -> Value {
    fs::read_to_string(paths.update_state_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or_else(|| json!({}))
}

fn update_state_save(paths: &Paths, state: &Value) {
    let text = format!("{}\n", json_pretty(state));
    let _ = secure_write(&paths.update_state_file(), text.as_bytes());
}

/// 给 doctor / status 用：返回 `(最新版本, 是否有更新, 错误)`。
pub fn cmd_update_status<'a, A: Into<UpdateArgRef<'a>>>(
    paths: &Paths,
    args: A,
) -> (String, bool, String) {
    let src = update_source(paths, args.into());
    let latest = update_latest_version(&src);
    if latest.is_empty() {
        return (String::new(), false, "发布源不可达".to_string());
    }
    let newer = ver_newer(&latest, proxyctl_core::VERSION);
    (latest, newer, String::new())
}

fn safe_rel_path(rel: &str) -> Option<PathBuf> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn entry_rel_path<R: Read>(entry: &tar::Entry<'_, R>) -> Result<PathBuf, String> {
    let raw = entry.path_bytes();
    let s = String::from_utf8_lossy(&raw);
    let bad = s.starts_with('/')
        || s.contains('\0')
        || s.split('/').any(|seg| seg == "..");
    if bad {
        return Err(format!("归档里有可疑路径，拒绝安装：{s}"));
    }
    let p = entry
        .path()
        .map_err(|e| format!("归档路径无法解析：{e}"))?;
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!("归档里有可疑路径，拒绝安装：{}", p.display()));
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => {
                return Err(format!("归档里有可疑路径，拒绝安装：{}", p.display()));
            }
        }
    }
    Ok(out)
}

/// 解包 tar.gz：先整包检查路径/条目类型，再落盘，防路径穿越与符号链接逃逸。
fn extract_archive(archive_path: &Path, ext: &Path) -> Result<(), String> {
    fs::create_dir_all(ext).map_err(|e| format!("创建解包目录失败：{e}"))?;
    {
        let file = File::open(archive_path).map_err(|e| format!("解包失败：{e}"))?;
        let mut archive = Archive::new(GzDecoder::new(file));
        let entries = archive
            .entries()
            .map_err(|e| format!("解包失败：{e}"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("解包失败：{e}"))?;
            let et = entry.header().entry_type();
            let rel = entry_rel_path(&entry)?;
            if rel.as_os_str().is_empty() {
                if et.is_dir() {
                    continue;
                }
                return Err("归档里有可疑路径，拒绝安装：空路径".to_string());
            }
            if !(et.is_dir() || et.is_file()) {
                return Err(format!(
                    "归档里有不支持的条目类型，拒绝安装：{}",
                    rel.display()
                ));
            }
        }
    }
    let file = File::open(archive_path).map_err(|e| format!("解包失败：{e}"))?;
    let mut archive = Archive::new(GzDecoder::new(file));
    let entries = archive
        .entries()
        .map_err(|e| format!("解包失败：{e}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("解包失败：{e}"))?;
        let et = entry.header().entry_type();
        let rel = entry_rel_path(&entry)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = ext.join(&rel);
        if et.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("解包失败：{e}"))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("解包失败：{e}"))?;
            }
            entry
                .unpack(&target)
                .map_err(|e| format!("解包失败：{e}"))?;
        }
    }
    Ok(())
}

struct InstallPlan {
    newroot: PathBuf,
    files: Vec<Value>,
}

fn prepare_install(ext: &Path, want: &str) -> Result<InstallPlan, String> {
    let mut roots = Vec::new();
    let rd = fs::read_dir(ext).map_err(|e| format!("读取解包目录失败：{e}"))?;
    for ent in rd.flatten() {
        if ent.path().is_dir() {
            roots.push(ent.path());
        }
    }
    if roots.len() != 1 {
        return Err(format!(
            "归档结构异常：期望单个顶层目录，实际 {} 个",
            roots.len()
        ));
    }
    let newroot = roots.remove(0);
    let manifest_path = newroot.join("MANIFEST.json");
    if !manifest_path.exists() {
        return Err("归档缺少 MANIFEST.json，无法校验".to_string());
    }
    let text =
        fs::read_to_string(&manifest_path).map_err(|e| format!("读取 MANIFEST.json 失败：{e}"))?;
    let manifest: Value =
        serde_json::from_str(&text).map_err(|e| format!("MANIFEST.json 解析失败：{e}"))?;
    if !manifest.is_object() {
        return Err("MANIFEST.json 格式异常".to_string());
    }
    if let Some(os) = manifest.get("os").and_then(|v| v.as_str()) {
        if !os.is_empty() && os != platform_os() {
            return Err(format!(
                "平台不匹配：归档是 {os}，当前是 {}",
                platform_os()
            ));
        }
    }
    if let Some(arch) = manifest.get("arch").and_then(|v| v.as_str()) {
        if !arch.is_empty() && arch != platform_arch() {
            return Err(format!(
                "架构不匹配：归档是 {arch}，当前是 {}",
                platform_arch()
            ));
        }
    }
    let mver = match manifest.get("version") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "null".to_string(),
        Some(other) => other.to_string(),
    };
    if mver != want {
        return Err(format!("版本不一致：清单写 {mver}，请求 {want}"));
    }
    let files = manifest
        .get("files")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut bad = Vec::new();
    for f in &files {
        let Some(rel_str) = f.get("path").and_then(|v| v.as_str()) else {
            bad.push("文件条目缺少 path".to_string());
            continue;
        };
        let Some(rel) = safe_rel_path(rel_str) else {
            bad.push(format!("{rel_str} 路径不合法"));
            continue;
        };
        let p = newroot.join(&rel);
        if !p.is_file() {
            bad.push(format!("{rel_str} 缺失"));
            continue;
        }
        let bytes = match fs::read(&p) {
            Ok(b) => b,
            Err(e) => {
                bad.push(format!("{rel_str} 读取失败：{e}"));
                continue;
            }
        };
        let expected = f.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
        if sha256_bytes(&bytes) != expected {
            bad.push(format!("{rel_str} 校验和不符"));
        }
    }
    if !bad.is_empty() {
        return Err(format!("归档内容校验失败：\n  {}", bad.join("\n  ")));
    }
    Ok(InstallPlan { newroot, files })
}

fn replace_files(paths: &Paths, plan: &InstallPlan) -> Result<Vec<String>, String> {
    let root = paths.root();
    let mut replaced: Vec<String> = Vec::new();
    for f in &plan.files {
        let Some(rel_str) = f.get("path").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(rel) = safe_rel_path(rel_str) else {
            continue;
        };
        let first = rel
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .unwrap_or_default();
        if PROTECTED_PREFIXES.contains(&first.as_str()) {
            continue;
        }
        let src = plan.newroot.join(&rel);
        let dst = root.join(&rel);
        if let Ok(meta) = fs::symlink_metadata(&dst) {
            if meta.file_type().is_symlink() {
                return Err(format!("拒绝替换符号链接：{}", dst.display()));
            }
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
        }
        let fname = dst
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let tmp = dst.with_file_name(format!("{fname}.update-tmp"));
        let res = (|| -> std::io::Result<()> {
            fs::copy(&src, &tmp)?;
            let exec = fs::metadata(&src)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false);
            let mode = if exec { 0o755 } else { 0o644 };
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
            fs::rename(&tmp, &dst)?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(format!("复制文件失败：{e}"));
        }
        replaced.push(rel_str.replace('\\', "/"));
    }
    let manifest_src = plan.newroot.join("MANIFEST.json");
    if manifest_src.exists() {
        let dst = root.join("MANIFEST.json");
        let tmp = root.join("MANIFEST.json.update-tmp");
        let res = (|| -> std::io::Result<()> {
            fs::copy(&manifest_src, &tmp)?;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
            fs::rename(&tmp, &dst)?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(format!("替换 MANIFEST.json 失败：{e}"));
        }
        if !replaced.iter().any(|r| r == "MANIFEST.json") {
            replaced.push("MANIFEST.json".to_string());
        }
    }
    Ok(replaced)
}

fn core_stoppable(paths: &Paths) -> bool {
    let pid = match proc::running_pid(paths, &SystemRunner) {
        Some(p) => p,
        None => return true,
    };
    if current_euid() == 0 {
        return true;
    }
    let (rc, o) = run_cmd(
        &[
            "ps".to_string(),
            "-o".to_string(),
            "uid=".to_string(),
            "-p".to_string(),
            pid.to_string(),
        ],
        5,
    );
    if rc == 0 {
        if let Ok(uid) = o.trim().parse::<u32>() {
            if uid == current_euid() {
                return true;
            }
        }
    }
    let (rc, _) = run_cmd(
        &["sudo".to_string(), "-n".to_string(), "true".to_string()],
        10,
    );
    rc == 0
}

fn health_check(paths: &Paths, cfg: &Value, was_running: bool, no_restart: bool, quiet: bool) -> Vec<String> {
    let mut problems = Vec::new();
    let all_nodes = cfg
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    if all_nodes == 0 || config::enabled_nodes(cfg).is_empty() {
        if !quiet {
            info("还没配节点，跳过配置校验（proxyctl import 之后跑 proxyctl doctor 复查）");
        }
        return problems;
    }
    let (okc, o) = apply::check_config(paths, cfg);
    if !okc {
        let detail: String = o.trim().chars().take(200).collect();
        problems.push(format!("配置校验失败：{detail}"));
        return problems;
    }
    if !was_running || no_restart {
        return problems;
    }
    if !core_stoppable(paths) {
        if !quiet {
            warn("内核以 root 运行（TUN 模式），当前用户无权重启，跳过运行验证");
            info("升级只做了配置校验；确认没问题后跑 sudo proxyctl restart 让新版本真正生效");
        }
        return problems;
    }
    let _ = proc::stop_core(paths, &SystemRunner);
    if let Err(e) = proc::start_core(cfg, paths, &SystemRunner) {
        problems.push(format!("内核起不来：{e}"));
        return problems;
    }
    match clash::api_get(paths, "/version", None, 5, None) {
        Ok(d) => {
            let has = d
                .get("version")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            if !has {
                problems.push("内核起来了但 clash api 无响应".to_string());
            }
        }
        Err(e) => problems.push(format!("内核 API 不可达：{e}")),
    }
    problems
}

/// `proxyctl update [--check|--auto]`。任何一步失败都回滚到升级前的快照。
pub fn cmd_update(paths: &Paths, args: &UpdateArgs) -> i32 {
    let source = update_source(paths, args);
    let emit = |payload: &Value| {
        if args.json {
            out(&json_line(payload));
        }
    };
    let cur = proxyctl_core::VERSION;

    let latest = update_latest_version(&source);
    if latest.is_empty() {
        update_log(paths, &format!("检查失败：发布源不可用（{source}）"));
        if args.json {
            emit(&json!({"ok": false, "error": "发布源不可用", "source": source}));
            return 1;
        }
        if args.auto_mode {
            update_log(paths, "自动更新跳过：发布源不可达");
            return 0;
        }
        return die(&format!(
            "连不上发布源：{source}\n  用 --source 指定本地目录或镜像，例如 --source ./dist"
        ));
    }

    let want = args
        .version
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| latest.clone());
    let newer = ver_newer(&want, cur);
    if !newer && !args.force {
        update_log(paths, &format!("已是最新（{cur}），远端 {latest}"));
        if args.json {
            emit(&json!({"ok": true, "up_to_date": true, "current": cur, "latest": latest}));
        } else {
            ok(&format!("已是最新版本 {cur}（远端 {latest}）"));
        }
        return 0;
    }
    if args.check {
        if args.json {
            emit(&json!({
                "ok": true,
                "up_to_date": false,
                "current": cur,
                "latest": latest,
                "target": want,
            }));
        } else {
            ok(&format!("有新版本：{cur} → {want}"));
            info("安装：proxyctl update");
        }
        return 0;
    }

    if !args.json {
        out(&format!("\n升级 {cur} → {want}"));
    }
    let artifact = artifact_name(&want);
    let work = match tempfile::Builder::new()
        .prefix("proxyctl-update-")
        .tempdir()
    {
        Ok(t) => t,
        Err(e) => {
            let msg = format!("创建临时目录失败：{e}");
            update_log(paths, &msg);
            if args.json {
                emit(&json!({"ok": false, "error": msg}));
                return 1;
            }
            return die(&msg);
        }
    };
    let dest = work.path().join(&artifact);
    if !args.json {
        info(&format!("下载 {artifact} …"));
    }
    let got = match download_source(&source, &artifact, &dest, 180) {
        Ok(g) => g,
        Err(e) => {
            let msg = format!("下载失败：{e}");
            update_log(paths, &msg);
            if args.json {
                emit(&json!({"ok": false, "error": msg, "artifact": artifact}));
                return 1;
            }
            return die(&msg);
        }
    };

    let want_sum = read_source(&source, &format!("{artifact}.sha256"), 15)
        .ok()
        .and_then(|s| s.split_whitespace().next().map(|x| x.to_string()))
        .unwrap_or_default();
    if !want_sum.is_empty() && want_sum.to_lowercase() != got.to_lowercase() {
        update_log(paths, &format!("校验失败：期望 {want_sum} 实际 {got}"));
        if args.json {
            emit(&json!({
                "ok": false,
                "error": "校验和不符",
                "expected": want_sum,
                "actual": got,
            }));
            return 1;
        }
        return die(&format!(
            "归档校验和不符，拒绝安装\n  期望 {want_sum}\n  实际 {got}"
        ));
    }
    if want_sum.is_empty() && !args.json {
        warn("发布源没提供 .sha256，跳过校验和比对（仅校验了归档结构）");
    }

    let ext = work.path().join("extract");
    if let Err(e) = extract_archive(&dest, &ext) {
        update_log(paths, &format!("解包失败：{e}"));
        if args.json {
            emit(&json!({"ok": false, "error": format!("解包失败：{e}")}));
            return 1;
        }
        return die(&format!("解包失败：{e}"));
    }
    let plan = match prepare_install(&ext, &want) {
        Ok(p) => p,
        Err(e) => {
            update_log(paths, &e);
            if args.json {
                emit(&json!({"ok": false, "error": e}));
                return 1;
            }
            return die(&e);
        }
    };
    if !args.json {
        info(&format!("校验通过（{} 个文件）", plan.files.len()));
    }

    let snap = match snapshot_create(paths, &format!("before-update-{want}"), args.json) {
        Ok(s) => s,
        Err(e) => {
            let msg = format!("快照失败：{e}");
            update_log(paths, &msg);
            if args.json {
                emit(&json!({"ok": false, "error": msg}));
                return 1;
            }
            return die(&msg);
        }
    };

    let replaced = match replace_files(paths, &plan) {
        Ok(r) => r,
        Err(e) => {
            update_log(paths, &format!("替换失败，回滚：{e}"));
            let _ = snapshot_restore(paths, &snap, true);
            if args.json {
                emit(&json!({
                    "ok": false,
                    "error": format!("替换失败，已回滚：{e}"),
                    "rolled_back_to": cur,
                }));
                return 1;
            }
            return die(&format!("替换失败，已回滚：{e}"));
        }
    };
    if !args.json {
        ok(&format!("已替换 {} 个文件", replaced.len()));
    }

    let cfg_opt = config::try_load_cfg(paths);
    let (problems, was_running) = match &cfg_opt {
        Some(cfg) => {
            let was_running = proc::running_pid(paths, &SystemRunner).is_some();
            (
                health_check(paths, cfg, was_running, args.no_restart, args.json),
                was_running,
            )
        }
        None => {
            let core = config::core_path(paths, &config::default_cfg());
            let (rc, o) = run_cmd(&[core.to_string_lossy().to_string(), "version".to_string()], 10);
            let probs = if rc == 0 {
                Vec::new()
            } else {
                vec![format!(
                    "新版本内核跑不起来：{}",
                    o.trim().chars().take(200).collect::<String>()
                )]
            };
            (probs, false)
        }
    };
    if !problems.is_empty() {
        update_log(
            paths,
            &format!("健康检查失败，回滚：{}", problems.join("；")),
        );
        let _ = snapshot_restore(paths, &snap, true);
        if was_running {
            if let Some(cfg) = &cfg_opt {
                let _ = proc::start_core(cfg, paths, &SystemRunner);
            }
        }
        if !args.json {
            err_msg("新版本健康检查未通过，已回滚：");
            for p in &problems {
                out(&format!("    · {p}"));
            }
        } else {
            emit(&json!({
                "ok": false,
                "error": "健康检查失败，已回滚",
                "problems": problems,
                "rolled_back_to": cur,
            }));
        }
        return 1;
    }

    let state = json!({
        "last_check": Local::now()
            .naive_local()
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string(),
        "last_version": want,
        "last_ok": true,
    });
    update_state_save(paths, &state);
    update_log(paths, &format!("升级成功 {cur} → {want}"));
    if args.json {
        emit(&json!({
            "ok": true,
            "from": cur,
            "to": want,
            "snapshot": snap.to_string_lossy(),
            "files": replaced,
        }));
    } else {
        ok(&format!("升级完成：{cur} → {want}"));
        let snap_name = snap
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        info(&format!(
            "回滚随时可用：proxyctl snapshot restore {snap_name}"
        ));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::{snapshot_list, snapshot_load, snapshot_verify};
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use proxyctl_core::io_utils::sha256_bytes;
    use std::os::unix::fs::PermissionsExt;

    fn setup_root() -> (tempfile::TempDir, Paths) {
        let td = tempfile::tempdir().unwrap();
        let paths = Paths::new(td.path());
        fs::create_dir_all(paths.runtime_dir()).unwrap();
        (td, paths)
    }

    fn write_exec(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn valid_cfg(api_port: u16) -> Value {
        json!({
            "client": { "api_port": api_port, "mixed_port": 1 },
            "nodes": [{
                "name": "n1",
                "type": "vless",
                "server": "127.0.0.1",
                "port": 443,
                "uuid": "11111111-1111-1111-1111-111111111111"
            }],
            "active": "n1"
        })
    }

    struct ReleaseOpts {
        os: Option<String>,
        arch: Option<String>,
        manifest_version: Option<String>,
        extra_files: Vec<(String, String)>,
        wrong_hash_for: Option<String>,
        broken_core: bool,
    }

    impl Default for ReleaseOpts {
        fn default() -> Self {
            Self {
                os: None,
                arch: None,
                manifest_version: None,
                extra_files: Vec::new(),
                wrong_hash_for: None,
                broken_core: false,
            }
        }
    }

    /// 在 dist 目录生成一个完整的本地发布源，返回 (artifact 名, 归档路径)。
    fn make_release(dist: &Path, ver: &str, opts: ReleaseOpts) -> (String, PathBuf) {
        fs::create_dir_all(dist).unwrap();
        let artifact = artifact_name(ver);
        let top = artifact.trim_end_matches(".tar.gz").to_string();
        let stage = dist.join("stage").join(&top);
        let _ = fs::remove_dir_all(dist.join("stage"));
        fs::create_dir_all(&stage).unwrap();
        write_exec(&stage.join("proxyctl"), "#!/bin/sh\necho new-proxyctl\n");
        let core_script = if opts.broken_core {
            "#!/bin/sh\nif [ \"$1\" = \"check\" ]; then echo bad-config >&2; exit 1; fi\nexit 0\n"
        } else {
            "#!/bin/sh\nexit 0\n"
        };
        write_exec(&stage.join("bin").join("sing-box"), core_script);
        fs::write(stage.join("subcmd.py"), "new-subcmd\n").unwrap();
        fs::write(stage.join("README.md"), "new-readme\n").unwrap();
        for (rel, content) in &opts.extra_files {
            let p = stage.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&p, content).unwrap();
        }
        let mut files = Vec::new();
        for rel in ["proxyctl", "bin/sing-box", "subcmd.py", "README.md"] {
            let p = stage.join(rel);
            let bytes = fs::read(&p).unwrap();
            let hash = if opts.wrong_hash_for.as_deref() == Some(rel) {
                "0".repeat(64)
            } else {
                sha256_bytes(&bytes)
            };
            files.push(json!({
                "path": rel,
                "size": bytes.len(),
                "sha256": hash,
            }));
        }
        for (rel, content) in &opts.extra_files {
            let bytes = content.as_bytes();
            files.push(json!({
                "path": rel,
                "size": bytes.len(),
                "sha256": sha256_bytes(bytes),
            }));
        }
        let manifest = json!({
            "name": "proxyctl",
            "version": opts.manifest_version.clone().unwrap_or_else(|| ver.to_string()),
            "os": opts.os.clone().unwrap_or_else(|| platform_os().to_string()),
            "arch": opts.arch.clone().unwrap_or_else(|| platform_arch()),
            "files": files,
        });
        fs::write(
            stage.join("MANIFEST.json"),
            format!("{}\n", json_pretty(&manifest)),
        )
        .unwrap();

        let archive_path = dist.join(&artifact);
        let enc = GzEncoder::new(File::create(&archive_path).unwrap(), Compression::default());
        let mut builder = tar::Builder::new(enc);
        builder.append_dir_all(&top, &stage).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        let digest = sha256_bytes(&fs::read(&archive_path).unwrap());
        fs::write(
            dist.join(format!("{artifact}.sha256")),
            format!("{digest}  {artifact}\n"),
        )
        .unwrap();
        fs::write(dist.join("latest.txt"), format!("{ver}\n")).unwrap();
        (artifact, archive_path)
    }

    fn setup_existing_root(paths: &Paths) {
        write_exec(&paths.root().join("proxyctl"), "#!/bin/sh\necho old-proxyctl\n");
        write_exec(
            &paths.root().join("bin").join("sing-box"),
            "#!/bin/sh\nexit 0\n",
        );
        fs::write(paths.root().join("subcmd.py"), "old-subcmd\n").unwrap();
        fs::write(paths.root().join("README.md"), "old-readme\n").unwrap();
        fs::write(paths.root().join("MANIFEST.json"), "{\"version\":\"old\"}\n").unwrap();
        fs::write(paths.nodes_json(), json_pretty(&valid_cfg(1))).unwrap();
        fs::write(paths.subs_json(), "{\"subs\":[]}\n").unwrap();
        fs::write(paths.runtime_dir().join("user_marker"), "keep-me").unwrap();
    }

    #[test]
    fn version_comparison() {
        assert!(ver_newer("0.3.1", "0.3.0"));
        assert!(!ver_newer("0.3.0", "0.3.0"));
        assert!(!ver_newer("0.9.0", "0.10.0"));
        assert!(ver_newer("1.0.0", "0.99.99"));
        assert!(ver_newer("0.3.1.1", "0.3.1"));
        assert_eq!(ver_tuple("v0.3.1"), (0, 3, 1, 0));
        assert_eq!(ver_tuple("0.3.1-rc2+build"), (0, 3, 1, 0));
        assert_eq!(ver_tuple("bad"), (0, 0, 0, 0));
        assert_eq!(
            join_source("https://h/p/", "x.txt"),
            "https://h/p/x.txt"
        );
        assert_eq!(join_source("/a/b", "x.txt"), "/a/b/x.txt");
        assert!(artifact_name("9.9.9").starts_with("proxyctl-9.9.9-"));
    }

    #[test]
    fn update_source_priority_and_latest_version() {
        let (td, paths) = setup_root();
        let dist = td.path().join("dist");
        fs::create_dir_all(&dist).unwrap();
        fs::write(dist.join("latest.txt"), "9.9.9\n").unwrap();
        let dist_s = dist.to_string_lossy().to_string();
        assert_eq!(update_latest_version(&dist_s), "9.9.9");
        assert_eq!(
            update_latest_version(&td.path().join("nope").to_string_lossy()),
            ""
        );

        let saved_env = std::env::var("PROXYCTL_UPDATE_SOURCE").ok();
        std::env::remove_var("PROXYCTL_UPDATE_SOURCE");
        fs::write(
            paths.nodes_json(),
            json_pretty(&json!({"update": {"source": dist_s}})),
        )
        .unwrap();
        assert_eq!(update_source(&paths, None), dist_s);
        let args = UpdateArgs {
            source: Some("override-src".to_string()),
            ..Default::default()
        };
        assert_eq!(update_source(&paths, &args), "override-src");
        assert_eq!(update_source(&paths, Some(&args)), "override-src");

        std::env::set_var("PROXYCTL_UPDATE_SOURCE", "/env/source");
        assert_eq!(update_source(&paths, None), "/env/source");
        match saved_env {
            Some(v) => std::env::set_var("PROXYCTL_UPDATE_SOURCE", v),
            None => std::env::remove_var("PROXYCTL_UPDATE_SOURCE"),
        }
        let (latest, newer, why) = cmd_update_status(&paths, None);
        assert_eq!(latest, "9.9.9");
        assert!(newer);
        assert_eq!(why, "");
        let (latest, newer, why) = cmd_update_status(&paths, &UpdateArgs::default());
        assert_eq!(latest, "9.9.9");
        assert!(newer);
        assert!(why.is_empty());
    }

    #[test]
    fn local_source_upgrade_success_preserves_data() {
        let (td, paths) = setup_root();
        setup_existing_root(&paths);
        let dist = td.path().join("dist");
        let (_artifact, _) = make_release(
            &dist,
            "9.9.9",
            ReleaseOpts {
                extra_files: vec![
                    ("nodes.json".to_string(), "EVIL-NODES".to_string()),
                    ("subs.json".to_string(), "EVIL-SUBS".to_string()),
                    ("runtime/config.json".to_string(), "EVIL-RUNTIME".to_string()),
                    ("backups/evil.txt".to_string(), "EVIL-BACKUP".to_string()),
                ],
                ..Default::default()
            },
        );
        let rc = cmd_update(
            &paths,
            &UpdateArgs {
                source: Some(dist.to_string_lossy().to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 0);
        assert_eq!(
            fs::read_to_string(paths.root().join("proxyctl")).unwrap(),
            "#!/bin/sh\necho new-proxyctl\n"
        );
        let mode = fs::metadata(paths.root().join("proxyctl"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755);
        assert_eq!(
            fs::read_to_string(paths.root().join("subcmd.py")).unwrap(),
            "new-subcmd\n"
        );
        let manifest: Value = serde_json::from_str(
            &fs::read_to_string(paths.root().join("MANIFEST.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["version"], "9.9.9");

        // 受保护文件绝不被覆盖
        assert_eq!(
            fs::read_to_string(paths.nodes_json()).unwrap(),
            json_pretty(&valid_cfg(1))
        );
        assert_eq!(
            fs::read_to_string(paths.subs_json()).unwrap(),
            "{\"subs\":[]}\n"
        );
        assert_eq!(
            fs::read_to_string(paths.runtime_dir().join("user_marker")).unwrap(),
            "keep-me"
        );
        assert!(!paths.root().join("backups").join("evil.txt").exists());
        assert!(!paths.runtime_dir().join("config.json").exists()
            || !fs::read_to_string(paths.runtime_dir().join("config.json"))
                .unwrap()
                .contains("EVIL-RUNTIME"));

        // 快照与状态
        let snaps = snapshot_list(&paths);
        assert_eq!(snaps.len(), 1);
        let meta = snapshot_load(&snaps[0]).unwrap();
        assert_eq!(meta["reason"], "before-update-9.9.9");
        assert!(snapshot_verify(&snaps[0]).0);
        assert_eq!(
            fs::read_to_string(snaps[0].join("proxyctl")).unwrap(),
            "#!/bin/sh\necho old-proxyctl\n"
        );
        let state = update_state_load(&paths);
        assert_eq!(state["last_version"], "9.9.9");
        assert_eq!(state["last_ok"], true);
        assert!(fs::read_to_string(paths.update_log_file())
            .unwrap()
            .contains("升级成功"));
    }

    #[test]
    fn checksum_mismatch_blocks_install() {
        let (td, paths) = setup_root();
        setup_existing_root(&paths);
        let dist = td.path().join("dist");
        let (artifact, _) = make_release(&dist, "9.9.9", ReleaseOpts::default());
        fs::write(
            dist.join(format!("{artifact}.sha256")),
            format!("{}  {artifact}\n", "0".repeat(64)),
        )
        .unwrap();
        let rc = cmd_update(
            &paths,
            &UpdateArgs {
                source: Some(dist.to_string_lossy().to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 1);
        assert_eq!(
            fs::read_to_string(paths.root().join("proxyctl")).unwrap(),
            "#!/bin/sh\necho old-proxyctl\n"
        );
        assert!(snapshot_list(&paths).is_empty());
        assert!(!paths.update_state_file().exists());
        assert!(fs::read_to_string(paths.update_log_file())
            .unwrap()
            .contains("校验失败"));
    }

    #[test]
    fn rejects_path_traversal_archive() {
        let (td, paths) = setup_root();
        setup_existing_root(&paths);
        let dist = td.path().join("dist");
        fs::create_dir_all(&dist).unwrap();
        let artifact = artifact_name("9.9.9");
        let archive_path = dist.join(&artifact);
        let enc = GzEncoder::new(File::create(&archive_path).unwrap(), Compression::default());
        let mut builder = tar::Builder::new(enc);
        let evil = format!("../../../../tmp/pc-evil-update-{}.txt", std::process::id());
        let data = b"evil";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        {
            let bytes = header.as_mut_bytes();
            bytes[..evil.len()].copy_from_slice(evil.as_bytes());
        }
        header.set_cksum();
        builder.append(&header, &data[..]).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        let digest = sha256_bytes(&fs::read(&archive_path).unwrap());
        fs::write(
            dist.join(format!("{artifact}.sha256")),
            format!("{digest}  {artifact}\n"),
        )
        .unwrap();
        fs::write(dist.join("latest.txt"), "9.9.9\n").unwrap();

        let ext = td.path().join("extract");
        let err = extract_archive(&archive_path, &ext).unwrap_err();
        assert!(err.contains("可疑路径"), "{err}");
        assert!(!Path::new(&evil).exists());

        let rc = cmd_update(
            &paths,
            &UpdateArgs {
                source: Some(dist.to_string_lossy().to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 1);
        assert_eq!(
            fs::read_to_string(paths.root().join("proxyctl")).unwrap(),
            "#!/bin/sh\necho old-proxyctl\n"
        );
        assert!(snapshot_list(&paths).is_empty());
        assert!(!Path::new(&evil).exists());
        assert!(safe_rel_path("../x").is_none());
        assert!(safe_rel_path("/etc/passwd").is_none());
        assert!(safe_rel_path("runtime/../../x").is_none());
        assert!(safe_rel_path("subcmd.py").is_some());
    }

    #[test]
    fn health_check_failure_rolls_back() {
        let (td, paths) = setup_root();
        setup_existing_root(&paths);
        let dist = td.path().join("dist");
        make_release(
            &dist,
            "9.9.9",
            ReleaseOpts {
                broken_core: true,
                ..Default::default()
            },
        );
        let rc = cmd_update(
            &paths,
            &UpdateArgs {
                source: Some(dist.to_string_lossy().to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 1);
        assert_eq!(
            fs::read_to_string(paths.root().join("proxyctl")).unwrap(),
            "#!/bin/sh\necho old-proxyctl\n"
        );
        assert_eq!(
            fs::read_to_string(paths.root().join("README.md")).unwrap(),
            "old-readme\n"
        );
        assert_eq!(
            fs::read_to_string(paths.root().join("MANIFEST.json")).unwrap(),
            "{\"version\":\"old\"}\n"
        );
        assert!(fs::read_to_string(paths.root().join("bin").join("sing-box"))
            .unwrap()
            .contains("exit 0"));
        assert!(fs::read_to_string(paths.update_log_file())
            .unwrap()
            .contains("健康检查失败，回滚"));
        assert!(!paths.update_state_file().exists());
    }

    #[test]
    fn manifest_validation_and_up_to_date() {
        let (td, paths) = setup_root();
        setup_existing_root(&paths);
        let dist = td.path().join("dist");
        let (_, _) = make_release(
            &dist,
            "9.9.9",
            ReleaseOpts {
                os: Some("plan9".to_string()),
                ..Default::default()
            },
        );
        let rc = cmd_update(
            &paths,
            &UpdateArgs {
                source: Some(dist.to_string_lossy().to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 1);
        assert!(fs::read_to_string(paths.update_log_file())
            .unwrap()
            .contains("平台不匹配"));

        let dist2 = td.path().join("dist2");
        make_release(
            &dist2,
            "9.9.9",
            ReleaseOpts {
                wrong_hash_for: Some("proxyctl".to_string()),
                ..Default::default()
            },
        );
        let rc = cmd_update(
            &paths,
            &UpdateArgs {
                source: Some(dist2.to_string_lossy().to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 1);
        assert!(fs::read_to_string(paths.update_log_file())
            .unwrap()
            .contains("校验和不符"));

        // 已是最新 / --check 不动文件
        let dist3 = td.path().join("dist3");
        make_release(&dist3, proxyctl_core::VERSION, ReleaseOpts::default());
        let rc = cmd_update(
            &paths,
            &UpdateArgs {
                source: Some(dist3.to_string_lossy().to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 0);
        assert_eq!(
            fs::read_to_string(paths.root().join("proxyctl")).unwrap(),
            "#!/bin/sh\necho old-proxyctl\n"
        );
        let dist4 = td.path().join("dist4");
        make_release(&dist4, "9.9.9", ReleaseOpts::default());
        let rc = cmd_update(
            &paths,
            &UpdateArgs {
                source: Some(dist4.to_string_lossy().to_string()),
                check: true,
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 0);
        assert_eq!(
            fs::read_to_string(paths.root().join("proxyctl")).unwrap(),
            "#!/bin/sh\necho old-proxyctl\n"
        );
        assert!(snapshot_list(&paths).is_empty());
    }
}
