//! 内核进程与端口控制：core 路径/版本/签名、端口与监听进程、PID 生命周期、
//! 日志按天归档与截断、`start_core_try` / `start_core` / `stop_core`。
//!
//! 对应 Python 版 `proxyctl` 中 `core_path`、`core_version_tuple`、
//! `core_quarantined`、`core_notarized`、`port_open`、`wait_port`、
//! `wait_port_free`、`listener_pids`、`pid_alive`、`running_pid`、
//! `pid_start_epoch`、`start_core_try`、`start_core`、`stop_core`。

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use chrono::{Local, NaiveDateTime, TimeZone};
use proxyctl_core::io_utils;
use proxyctl_core::Paths;
use serde_json::Value;

use crate::platform::{access_x_ok, current_euid, has_cmd, platform_os, CmdRunner};

/// 受信内核环境变量（helperd 以 root 运行时传入）。
pub const TRUSTED_CORE_ENV: &str = "PROXYCTL_TRUSTED_CORE";
const LOG_KEEP: usize = 7;
const LOG_MAX_BYTES: u64 = 8_000_000;
const LOG_TRIM_RATIO: f64 = 0.75;
const LOG_ROTATE_HARD_LIMIT: u64 = 20_000_000;

static CORE_PATH_WARNED: AtomicBool = AtomicBool::new(false);

fn cfg_str<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(|x| x.as_str())
}

fn cfg_u16(v: &Value, pointer: &str) -> Option<u16> {
    let x = v.pointer(pointer)?;
    if let Some(n) = x.as_u64() {
        return u16::try_from(n).ok();
    }
    if let Some(s) = x.as_str() {
        return s.trim().parse::<u16>().ok();
    }
    None
}

/// 校验 helper 传入的 root 拥有、组/他人不可写、非符号链接的可执行内核副本。
pub fn validate_trusted_core(p: &Path) -> std::result::Result<(), String> {
    let st = match fs::symlink_metadata(p) {
        Ok(st) => st,
        Err(e) => {
            return Err(format!(
                "受信内核不可用：{}（{e}）\n  这是特权助手传入的路径；请重装助手：sudo proxyctl helper install",
                p.display()
            ))
        }
    };
    let ft = st.file_type();
    let why = if ft.is_symlink() {
        Some("是符号链接".to_string())
    } else if !ft.is_file() {
        Some("不是普通文件".to_string())
    } else if st.uid() != 0 {
        Some(format!("属主不是 root（uid={}）", st.uid()))
    } else if st.mode() & 0o022 != 0 {
        Some(format!(
            "权限 {:03o} 允许组/他人写",
            st.mode() & 0o777
        ))
    } else if !access_x_ok(p) {
        Some("不可执行".to_string())
    } else {
        None
    };
    match why {
        None => Ok(()),
        Some(why) => Err(format!(
            "受信内核不可信：{}（{why}）\n  拒绝以 root 执行用户可篡改的程序；请重装助手：sudo proxyctl helper install",
            p.display()
        )),
    }
}

/// 解析内核路径。
///
/// * root + `PROXYCTL_TRUSTED_CORE`：只接受 root 拥有、组/他人不可写、非符号链接
///   的可执行文件，否则返回错误（绝不信任用户可写的 `nodes.json`）。
/// * 否则取 `cfg["core"]["path"]`，相对路径相对 `paths.root()` 解析；root 下若是
///   符号链接会打印一次警告。
pub fn core_path(cfg: &Value, paths: &Paths) -> Result<PathBuf> {
    if current_euid() == 0 {
        if let Ok(trusted) = std::env::var(TRUSTED_CORE_ENV) {
            let trusted = trusted.trim();
            if !trusted.is_empty() {
                let p = PathBuf::from(trusted);
                if let Err(msg) = validate_trusted_core(&p) {
                    bail!(msg);
                }
                return Ok(p);
            }
        }
    }
    let raw = cfg_str(cfg, "/core/path").unwrap_or("bin/sing-box");
    let p = Path::new(raw);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else {
        paths.root().join(p)
    };
    if current_euid() == 0 {
        if let Ok(meta) = fs::symlink_metadata(&resolved) {
            if meta.file_type().is_symlink()
                && !CORE_PATH_WARNED.swap(true, Ordering::SeqCst)
            {
                let real = fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
                eprintln!(
                    "! core.path 是符号链接：{} → {}\n  root 下这会信任 nodes.json 指向的任何程序；建议用 proxyctl helper install 走受信副本",
                    resolved.display(),
                    real.display()
                );
            }
        }
    }
    Ok(resolved)
}

/// 解析 `sing-box version` 输出中的语义化版本号（未知返回 `None`，按“支持”处理）。
pub fn parse_core_version(text: &str) -> Option<(u32, u32, u32)> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"\bversion\s+v?(\d+)\.(\d+)(?:\.(\d+))?").unwrap()
    });
    let c = re.captures(text)?;
    let major = c.get(1)?.as_str().parse().ok()?;
    let minor = c.get(2)?.as_str().parse().ok()?;
    let patch = c
        .get(3)
        .map(|m| m.as_str().parse().ok())
        .flatten()
        .unwrap_or(0);
    Some((major, minor, patch))
}

/// 运行 `[core, "version"]` 解析版本号，超时 10s。
pub fn core_version_tuple(core: &Path, runner: &dyn CmdRunner) -> Option<(u32, u32, u32)> {
    let argv = vec![core.to_string_lossy().into_owned(), "version".to_string()];
    let res = runner.run_cmd(&argv, Duration::from_secs(10));
    parse_core_version(&res.combined())
}

/// 从配置解析 core 后取版本号。
pub fn core_version_tuple_cfg(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
) -> Option<(u32, u32, u32)> {
    let core = core_path(cfg, paths).ok()?;
    core_version_tuple(&core, runner)
}

/// macOS 上内核文件是否带 `com.apple.quarantine` 隔离属性（诊断用）。
pub fn core_quarantined(core: &Path, runner: &dyn CmdRunner) -> bool {
    if platform_os() != "darwin" || !has_cmd("xattr") {
        return false;
    }
    let argv = vec![
        "xattr".to_string(),
        core.to_string_lossy().into_owned(),
    ];
    let res = runner.run_cmd(&argv, Duration::from_secs(5));
    res.rc == 0 && res.combined().contains("com.apple.quarantine")
}

/// macOS 上内核是否通过 `spctl -a -t exec` 校验（诊断用，不阻塞启动）。
pub fn core_notarized(core: &Path, runner: &dyn CmdRunner) -> bool {
    if platform_os() != "darwin" || !has_cmd("spctl") {
        return false;
    }
    let argv = vec![
        "spctl".to_string(),
        "-a".to_string(),
        "-t".to_string(),
        "exec".to_string(),
        core.to_string_lossy().into_owned(),
    ];
    runner.run_cmd(&argv, Duration::from_secs(10)).rc == 0
}

/// 尝试连接 `host:port`（默认 `127.0.0.1:10808` 之类的本机端口）。
pub fn port_open(port: u16, host: &str, timeout: Duration) -> bool {
    let addrs: Vec<_> = match (host, port).to_socket_addrs() {
        Ok(it) => it.collect(),
        Err(_) => return false,
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, timeout).is_ok() {
            return true;
        }
    }
    false
}

/// 轮询等待端口可连接（默认 8s，200ms 间隔）。
pub fn wait_port(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if port_open(port, "127.0.0.1", Duration::from_millis(500)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// 解析 `lsof -t` 输出为 pid 列表（去重、保持顺序）。
pub fn parse_lsof_pids(text: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        if let Ok(pid) = s.parse::<u32>() {
            if !out.contains(&pid) {
                out.push(pid);
            }
        }
    }
    out
}

/// 解析 `ss -ltnp` 输出中的 `pid=NNN`（去重、保持顺序）。
pub fn parse_ss_pids(text: &str) -> Vec<u32> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"pid=(\d+)").unwrap());
    let mut out = Vec::new();
    for c in re.captures_iter(text) {
        if let Ok(pid) = c[1].parse::<u32>() {
            if !out.contains(&pid) {
                out.push(pid);
            }
        }
    }
    out
}

fn listener_pids_macos(port: u16, runner: &dyn CmdRunner) -> Vec<u32> {
    let base = vec![
        "lsof".to_string(),
        "-nP".to_string(),
        "-iTCP:".to_string() + &port.to_string(),
        "-sTCP:LISTEN".to_string(),
        "-t".to_string(),
    ];
    let res = runner.run_cmd(&base, Duration::from_secs(10));
    let mut pids = if res.rc == 0 {
        parse_lsof_pids(&res.combined())
    } else {
        Vec::new()
    };
    if pids.is_empty() {
        // 非 root 看不到 root 进程（TUN 内核）的 socket，用 sudo -n 再试一次。
        let mut argv = vec!["sudo".to_string(), "-n".to_string()];
        argv.extend(base);
        let res2 = runner.run_cmd(&argv, Duration::from_secs(10));
        if res2.rc == 0 {
            pids = parse_lsof_pids(&res2.combined());
        }
    }
    pids
}

fn listener_pids_linux(port: u16, runner: &dyn CmdRunner) -> Vec<u32> {
    let argv = vec![
        "ss".to_string(),
        "-ltnpH".to_string(),
        format!("sport = :{port}"),
    ];
    let res = runner.run_cmd(&argv, Duration::from_secs(10));
    if res.rc == 0 {
        let pids = parse_ss_pids(&res.combined());
        if !pids.is_empty() {
            return pids;
        }
        // ss 成功但没显示 pid（非 root 看不到别人进程）时，退回 lsof 再试。
    }
    if has_cmd("lsof") {
        let mut argv = vec![
            "lsof".to_string(),
            "-nP".to_string(),
            format!("-iTCP:{port}"),
            "-sTCP:LISTEN".to_string(),
            "-t".to_string(),
        ];
        let res = runner.run_cmd(&argv, Duration::from_secs(10));
        let mut pids = if res.rc == 0 {
            parse_lsof_pids(&res.combined())
        } else {
            Vec::new()
        };
        if pids.is_empty() {
            argv.insert(0, "sudo".to_string());
            argv.insert(1, "-n".to_string());
            let res2 = runner.run_cmd(&argv, Duration::from_secs(10));
            if res2.rc == 0 {
                pids = parse_lsof_pids(&res2.combined());
            }
        }
        return pids;
    }
    Vec::new()
}

/// 监听指定端口的进程 pid（macOS `lsof`，Linux `ss` + `lsof` 兜底）。
///
/// 非 root 可能看不到 root 所有的 TUN 内核 socket；返回空不等于端口空闲。
pub fn listener_pids(port: u16, runner: &dyn CmdRunner) -> Vec<u32> {
    if platform_os() == "linux" {
        listener_pids_linux(port, runner)
    } else {
        listener_pids_macos(port, runner)
    }
}

/// 端口是否已空闲（端口不可连接且没有监听进程）。
pub fn wait_port_free(port: u16, timeout: Duration, runner: &dyn CmdRunner) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !port_open(port, "127.0.0.1", Duration::from_millis(500))
            && listener_pids(port, runner).is_empty()
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 进程是否存活。会先用 `waitpid(WNOHANG)` 回收自己的僵尸子进程
/// （僵尸会让 `kill(pid, 0)` 成功，导致 stop_core 误报“无法停止”）。
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let pid_i = pid as i32;
    let mut status: libc::c_int = 0;
    let w = unsafe { libc::waitpid(pid_i, &mut status, libc::WNOHANG) };
    if w == pid_i {
        return false;
    }
    let r = unsafe { libc::kill(pid_i, 0) };
    if r == 0 {
        return true;
    }
    matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EPERM))
}

/// 读取 PID 文件并确认进程存活且确实是 `sing-box`（防 pid 复用）。
/// 如果 pid 文件指向别的进程，会删掉过期 pid 文件并返回 `None`。
pub fn running_pid(paths: &Paths, runner: &dyn CmdRunner) -> Option<u32> {
    let raw = fs::read_to_string(paths.pid_file()).ok()?;
    let pid: u32 = raw.trim().parse().ok()?;
    if !pid_alive(pid) {
        return None;
    }
    let argv = vec![
        "ps".to_string(),
        "-o".to_string(),
        "comm=".to_string(),
        "-p".to_string(),
        pid.to_string(),
    ];
    let res = runner.run_cmd(&argv, Duration::from_secs(5));
    if res.rc == 0 && !res.combined().contains("sing-box") {
        let _ = fs::remove_file(paths.pid_file());
        return None;
    }
    Some(pid)
}

/// 解析 `ps -o lstart=` 输出（如 `Wed Nov  5 10:00:00 2026`）为本地时区 epoch 秒。
pub fn parse_ps_lstart(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text.split_whitespace().take(5).collect();
    if parts.len() < 5 {
        return None;
    }
    let s = parts.join(" ");
    let ndt = NaiveDateTime::parse_from_str(&s, "%a %b %d %H:%M:%S %Y").ok()?;
    Local
        .from_local_datetime(&ndt)
        .earliest()
        .map(|dt| dt.timestamp())
}

/// 解析 `ps -o etime=` 输出（`[[dd-]hh:]mm:ss`）为秒数。
pub fn parse_ps_etime(text: &str) -> Option<u64> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (h, m, sec) = match parts.as_slice() {
        [m, s] => (0u64, m.parse::<u64>().ok()?, s.parse::<u64>().ok()?),
        [h, m, s] => (
            h.parse::<u64>().ok()?,
            m.parse::<u64>().ok()?,
            s.parse::<u64>().ok()?,
        ),
        _ => return None,
    };
    Some(days * 86400 + h * 3600 + m * 60 + sec)
}

/// 进程启动时间（epoch 秒）。优先 `ps -o lstart=`，失败时退回 `etime=`。
pub fn pid_start_epoch(pid: u32, runner: &dyn CmdRunner) -> Option<i64> {
    let argv = vec![
        "ps".to_string(),
        "-o".to_string(),
        "lstart=".to_string(),
        "-p".to_string(),
        pid.to_string(),
    ];
    let res = runner.run_cmd(&argv, Duration::from_secs(5));
    if res.rc == 0 {
        if let Some(ts) = parse_ps_lstart(&res.combined()) {
            return Some(ts);
        }
    }
    let argv2 = vec![
        "ps".to_string(),
        "-o".to_string(),
        "etime=".to_string(),
        "-p".to_string(),
        pid.to_string(),
    ];
    let res2 = runner.run_cmd(&argv2, Duration::from_secs(5));
    if res2.rc == 0 {
        if let Some(elapsed) = parse_ps_etime(&res2.combined()) {
            return Some(chrono::Utc::now().timestamp() - elapsed as i64);
        }
    }
    None
}

/// 读取 `runtime/overrides.json`（不存在或损坏时返回空对象）。
pub fn overrides(paths: &Paths) -> Value {
    let p = paths.runtime_dir().join("overrides.json");
    match fs::read_to_string(&p) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) if v.is_object() => v,
            _ => Value::Object(Default::default()),
        },
        Err(_) => Value::Object(Default::default()),
    }
}

fn load_nodes_cfg(paths: &Paths) -> Value {
    fs::read_to_string(paths.nodes_json())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Object(Default::default()))
}

/// 有效混合端口：`overrides.json` > `cfg` > `nodes.json` > 10808。
pub fn effective_port(cfg: Option<&Value>, paths: &Paths) -> u16 {
    let ov = overrides(paths);
    if let Some(p) = cfg_u16(&ov, "/mixed_port") {
        return p;
    }
    if let Some(c) = cfg {
        if let Some(p) = cfg_u16(c, "/client/mixed_port") {
            return p;
        }
    }
    let nodes = load_nodes_cfg(paths);
    cfg_u16(&nodes, "/client/mixed_port").unwrap_or(10808)
}

/// 有效 Clash API 端口：`overrides.json` > `cfg` > `nodes.json` > 10813。
pub fn effective_api_port(cfg: Option<&Value>, paths: &Paths) -> u16 {
    let ov = overrides(paths);
    if let Some(p) = cfg_u16(&ov, "/api_port") {
        return p;
    }
    if let Some(c) = cfg {
        if let Some(p) = cfg_u16(c, "/client/api_port") {
            return p;
        }
    }
    let nodes = load_nodes_cfg(paths);
    cfg_u16(&nodes, "/client/api_port").unwrap_or(10813)
}

/// 当前日志单文件上限（字节）；`client.log_max_mb` 为 0 表示不限制。
pub fn log_cap_bytes(cfg: &Value) -> u64 {
    let mb = match cfg.pointer("/client/log_max_mb") {
        Some(v) => {
            if let Some(n) = v.as_f64() {
                n
            } else if let Some(s) = v.as_str() {
                s.trim().parse::<f64>().unwrap_or(8.0)
            } else {
                8.0
            }
        }
        None => LOG_MAX_BYTES as f64 / 1_000_000.0,
    };
    if mb <= 0.0 {
        return 0;
    }
    (mb * 1_000_000.0) as u64
}

/// 按天归档日志（`sing-box-YYYY-MM-DD.log`），保留最近 `LOG_KEEP` 份。
pub fn rotate_log(paths: &Paths) {
    let log = paths.singbox_log();
    let meta = match fs::metadata(&log) {
        Ok(m) => m,
        Err(_) => return,
    };
    if meta.len() == 0 {
        return;
    }
    let mtime = meta.mtime();
    let day = Local
        .timestamp_opt(mtime, 0)
        .single()
        .map(|dt| dt.date_naive())
        .unwrap_or_else(|| Local::now().date_naive());
    let today = Local::now().date_naive();
    if day == today && meta.len() < LOG_ROTATE_HARD_LIMIT {
        return;
    }
    let runtime = paths.runtime_dir();
    let mut target = runtime.join(format!("sing-box-{}.log", day.format("%Y-%m-%d")));
    let mut n = 1;
    while target.exists() {
        target = runtime.join(format!("sing-box-{}.{}.log", day.format("%Y-%m-%d"), n));
        n += 1;
    }
    if fs::rename(&log, &target).is_err() {
        return;
    }
    let mut archives = log_archives(paths);
    archives.sort_by(|a, b| b.cmp(a));
    for old in archives.into_iter().skip(LOG_KEEP) {
        let _ = fs::remove_file(old);
    }
}

fn log_archives(paths: &Paths) -> Vec<PathBuf> {
    let runtime = paths.runtime_dir();
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(&runtime) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("sing-box-") && name.ends_with(".log") {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    out
}

/// 原地截断超限日志到最近一部分，返回丢弃字节数（0 = 没动）。
///
/// 内核进程仍握着该 inode，改名会丢日志；所以只能 truncate + 重写尾部。
pub fn trim_log(paths: &Paths, max_bytes: u64) -> u64 {
    if max_bytes == 0 {
        return 0;
    }
    let log = paths.singbox_log();
    let meta = match fs::metadata(&log) {
        Ok(m) => m,
        Err(_) => return 0,
    };
    let size = meta.len();
    if size <= max_bytes {
        return 0;
    }
    let keep = ((max_bytes as f64 * LOG_TRIM_RATIO) as u64)
        .max((64 * 1024).min(max_bytes / 2))
        .min(size);
    let data = match fs::read(&log) {
        Ok(d) => d,
        Err(_) => return 0,
    };
    let mut tail = &data[(size - keep) as usize..];
    if let Some(pos) = tail.iter().position(|b| *b == b'\n') {
        tail = &tail[pos + 1..];
    }
    let dropped = size - tail.len() as u64;
    let now = Local::now().format("%Y-%m-%d %H:%M:%S");
    let head = format!(
        "\n--- log trimmed {now}：丢弃 {:.1} MB，单文件上限 {} MB ---\n",
        dropped as f64 / 1_000_000.0,
        max_bytes / 1_000_000
    );
    let mut buf = Vec::with_capacity(head.len() + tail.len());
    buf.extend_from_slice(head.as_bytes());
    buf.extend_from_slice(tail);
    if fs::write(&log, buf).is_err() {
        return 0;
    }
    dropped
}

fn tail_lines(path: &Path, n: usize) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

fn drop_own_pid(paths: &Paths, pid: u32) {
    let p = paths.pid_file();
    if let Ok(text) = fs::read_to_string(&p) {
        if text.trim() == pid.to_string() {
            let _ = fs::remove_file(&p);
        }
    }
}

/// 极简 HTTP GET `/version`：只用于确认 sing-box Clash API 已就绪。
fn api_version_ok(port: u16, secret_path: &Path) -> bool {
    let addr = match format!("127.0.0.1:{port}").parse::<std::net::SocketAddr>() {
        Ok(a) => a,
        Err(_) => return false,
    };
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(1)) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let secret = fs::read_to_string(secret_path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let mut req = format!(
        "GET /version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if !secret.is_empty() {
        req.push_str(&format!("Authorization: Bearer {secret}\r\n"));
    }
    req.push_str("\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > 64 * 1024 || buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    // 读到响应头就足够判断状态码。
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let first = text.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let _proto = parts.next();
    matches!(parts.next(), Some("200"))
}

/// `start_core_try` 的选项。
#[derive(Debug, Clone)]
pub struct StartCoreOptions {
    /// 已渲染好的 config.json 路径；`None` 时使用 `paths.config_json()`（必须已存在）。
    pub config_path: Option<PathBuf>,
    /// 等待 Clash API 就绪的超时（默认 12s）。
    pub ready_timeout: Duration,
    pub quiet: bool,
}

impl Default for StartCoreOptions {
    fn default() -> Self {
        Self {
            config_path: None,
            ready_timeout: Duration::from_secs(12),
            quiet: false,
        }
    }
}

/// 启动内核但不 `die`：返回 `(是否成功, 说明)`。
///
/// 注意：本 crate 不包含 sing-box 配置渲染（属于 `proxyctl-core`）。`config_path`
/// 为 `None` 时要求 `paths.config_json()` 已存在，否则返回失败。
pub fn start_core_try(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
    config_path: Option<&Path>,
) -> (bool, String) {
    let opts = StartCoreOptions {
        config_path: config_path.map(|p| p.to_path_buf()),
        ..Default::default()
    };
    start_core_try_with(cfg, paths, runner, &opts)
}

/// 带选项的 `start_core_try`（可调就绪超时，便于测试）。
pub fn start_core_try_with(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
    opts: &StartCoreOptions,
) -> (bool, String) {
    let core = match core_path(cfg, paths) {
        Ok(p) => p,
        Err(e) => return (false, format!("{e:#}")),
    };
    if !core.exists() {
        return (
            false,
            format!("内核不存在：{}（跑 proxyctl setup）", core.display()),
        );
    }
    if let Some(pid0) = running_pid(paths, runner) {
        return (
            false,
            format!("内核已在运行（pid {pid0}），拒绝启动第二个实例"),
        );
    }
    let cfgfile = match &opts.config_path {
        Some(p) => p.clone(),
        None => {
            let p = paths.config_json();
            if !p.exists() {
                return (
                    false,
                    format!("找不到配置：{}（请先写入配置）", p.display()),
                );
            }
            p
        }
    };
    let check_argv = vec![
        core.to_string_lossy().into_owned(),
        "check".to_string(),
        "-c".to_string(),
        cfgfile.to_string_lossy().into_owned(),
    ];
    let check = runner.run_cmd(&check_argv, Duration::from_secs(20));
    if check.rc != 0 {
        return (false, format!("配置校验失败：\n{}", check.combined_trimmed()));
    }

    let runtime = paths.runtime_dir();
    if let Err(e) = fs::create_dir_all(&runtime) {
        return (false, format!("创建运行目录失败：{e}"));
    }
    io_utils::handback(&runtime);
    rotate_log(paths);
    trim_log(paths, log_cap_bytes(cfg));

    let log_path = paths.singbox_log();
    if let Err(e) = io_utils::ensure_no_symlink(&log_path) {
        return (
            false,
            format!("无法打开日志 {}（符号链接或权限问题）：{e}", log_path.display()),
        );
    }
    let mut log_file = match OpenOptions::new()
        .write(true)
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&log_path)
    {
        Ok(f) => f,
        Err(e) => {
            return (
                false,
                format!(
                    "无法打开日志 {}（符号链接或权限问题）：{e}",
                    log_path.display()
                ),
            )
        }
    };
    let banner = format!(
        "\n--- proxyctl up {} ---\n",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    if let Err(e) = log_file.write_all(banner.as_bytes()) {
        return (false, format!("写入日志失败：{e}"));
    }
    let _ = log_file.flush();
    let _ = fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600));
    io_utils::handback(&log_path);

    let stderr_file = match log_file.try_clone() {
        Ok(f) => f,
        Err(e) => return (false, format!("无法复制日志句柄：{e}")),
    };
    let mut cmd = Command::new(&core);
    cmd.arg("run")
        .arg("-c")
        .arg(&cfgfile)
        .current_dir(&runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(stderr_file));
    // SAFETY: pre_exec 只调用 async-signal-safe 的 setsid(2)。
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (false, format!("无法启动内核：{e}")),
    };
    let pid = child.id();
    if let Err(e) = io_utils::secure_write(&paths.pid_file(), pid.to_string().as_bytes()) {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
        let _ = child.kill();
        return (false, format!("写入 pid 文件失败：{e}"));
    }

    let api_port = effective_api_port(Some(cfg), paths);
    let secret_path = paths.api_secret_file();
    let deadline = Instant::now() + opts.ready_timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let tail = tail_lines(&log_path, 15);
                drop_own_pid(paths, pid);
                let rc = status.code().unwrap_or_else(|| {
                    use std::os::unix::process::ExitStatusExt;
                    -status.signal().unwrap_or(0)
                });
                return (
                    false,
                    format!("内核启动即退出（rc={rc}），日志尾部：\n{tail}"),
                );
            }
            Ok(None) => {}
            Err(_) => {}
        }
        if api_version_ok(api_port, &secret_path) {
            return (true, format!("pid {pid}"));
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline - now;
        std::thread::sleep(remaining.min(Duration::from_millis(250)));
    }

    // 超时：杀掉整个进程组（setsid 后 pid == pgid），避免残留子进程占端口/TUN。
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let wait_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= wait_deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
    drop_own_pid(paths, pid);
    (
        false,
        format!(
            "内核 {} 秒内没有就绪，检查 runtime/sing-box.log",
            opts.ready_timeout.as_secs_f64()
        ),
    )
}

/// 启动内核；失败返回错误详情（调用方决定是否 `die` / 输出 JSON）。
pub fn start_core(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
) -> std::result::Result<u32, String> {
    let (ok, detail) = start_core_try(cfg, paths, runner, None);
    if !ok {
        return Err(detail);
    }
    running_pid(paths, runner).ok_or_else(|| "内核已启动但无法确认 pid".to_string())
}

/// `stop_core` 选项。
#[derive(Debug, Clone)]
pub struct StopCoreOptions {
    pub quiet: bool,
    /// 停止后清除 `overrides.json` 里的 `active`（默认 true）。
    pub clear_active: bool,
}

impl Default for StopCoreOptions {
    fn default() -> Self {
        Self {
            quiet: false,
            clear_active: true,
        }
    }
}

/// 优雅停止内核：SIGTERM → 最多等 6s → SIGKILL → 再等 2s → 清理 PID 文件。
pub fn stop_core(paths: &Paths, runner: &dyn CmdRunner) -> std::result::Result<(), String> {
    stop_core_with(paths, runner, &StopCoreOptions::default())
}

/// 带选项的 `stop_core`。
pub fn stop_core_with(
    paths: &Paths,
    runner: &dyn CmdRunner,
    opts: &StopCoreOptions,
) -> std::result::Result<(), String> {
    let pid = running_pid(paths, runner);
    let Some(pid) = pid else {
        let port = effective_port(None, paths);
        let pids = listener_pids(port, runner);
        if !pids.is_empty() {
            eprintln!(
                "! 端口 {port} 被别的进程占用（pid {pids:?}），不是本工具的实例，未处理"
            );
        }
        if !opts.quiet {
            println!("· 内核未在运行");
        }
        return Ok(());
    };
    let pid_i = pid as i32;
    let send = |sig: i32, flag: &str| -> std::result::Result<(), String> {
        let r = unsafe { libc::kill(pid_i, sig) };
        if r == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        // 权限不足（或别的错误）：尝试 sudo -n kill，保持与 Python 版一致。
        let argv = vec![
            "sudo".to_string(),
            "-n".to_string(),
            "kill".to_string(),
            flag.to_string(),
            pid.to_string(),
        ];
        let res = runner.run_cmd(&argv, Duration::from_secs(10));
        if res.rc != 0 {
            return Err(format!(
                "内核 pid {pid} 以 root 运行（TUN 模式），当前用户无权停止\n  未改动任何状态；请用：sudo proxyctl down"
            ));
        }
        Ok(())
    };
    send(libc::SIGTERM, "-TERM")?;

    for _ in 0..24 {
        if !pid_alive(pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if pid_alive(pid) {
        send(libc::SIGKILL, "-KILL")?;
        for _ in 0..20 {
            if !pid_alive(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if pid_alive(pid) {
        return Err(format!(
            "无法停止内核 pid {pid}（权限不足或进程卡在不可中断状态）\n  未删除 pid 文件；请用：sudo proxyctl down"
        ));
    }
    if !opts.quiet {
        println!("✔ 内核已停止（pid {pid}）");
    }
    let _ = fs::remove_file(paths.pid_file());
    if opts.clear_active {
        let mut ov = overrides(paths);
        if let Some(obj) = ov.as_object_mut() {
            obj.remove("active");
        }
        let text = serde_json::to_string(&ov).unwrap_or_else(|_| "{}".to_string());
        let p = paths.runtime_dir().join("overrides.json");
        if let Err(e) = io_utils::secure_write(&p, text.as_bytes()) {
            return Err(format!("写入 overrides.json 失败：{e}"));
        }
    }
    Ok(())
}
