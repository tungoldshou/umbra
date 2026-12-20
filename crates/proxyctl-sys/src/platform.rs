//! 平台抽象：OS/架构探测、root/uid 判断、以及带超时与进程组清理的命令执行器。
//!
//! 对应 Python 版 `proxyctl` 的 `sh()` / `platform_os()` / `platform_arch()` /
//! `has_cmd()` / `init_system()` / `have_root()`，以及 `helperd.py` 的
//! `_console_uid()` / `installer_uid()`。
//!
//! 所有对外部命令的调用都通过 [`CmdRunner`] 进行，生产环境默认使用
//! [`SystemRunner`]，测试可注入 mock 实现，保证不会碰真实宿主机。

use std::env;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;

/// 一次命令执行的结果。`rc` 与 Python `subprocess` 的 returncode 对齐：
/// 正常退出是退出码，被信号杀死是负数（`-signal`），超时固定 124，
/// 命令不存在固定 127。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdResult {
    pub rc: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdResult {
    /// 合并 stdout + stderr（不 strip），对应 Python 的 `(p.stdout or "") + (p.stderr or "")`。
    pub fn combined(&self) -> String {
        let mut s = String::with_capacity(self.stdout.len() + self.stderr.len());
        s.push_str(&self.stdout);
        s.push_str(&self.stderr);
        s
    }

    /// 合并并去掉首尾空白，对应 `proxyctl.sh()` 的返回值。
    pub fn combined_trimmed(&self) -> String {
        self.combined().trim().to_string()
    }

    pub fn ok(&self) -> bool {
        self.rc == 0
    }
}

/// 命令执行器抽象。生产用 [`SystemRunner`]，测试可注入 mock。
pub trait CmdRunner: Send + Sync {
    /// 运行 argv，最多等待 `timeout`。超时必须杀死整个进程组。
    fn run_cmd(&self, argv: &[String], timeout: Duration) -> CmdResult;

    /// 便捷方法：`&str` 参数列表。
    fn sh(&self, argv: &[&str], timeout: Duration) -> CmdResult {
        let owned: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
        self.run_cmd(&owned, timeout)
    }
}

/// 真实系统命令执行器：独立进程组（setsid），超时 `kill(-pgid, SIGKILL)`。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl CmdRunner for SystemRunner {
    fn run_cmd(&self, argv: &[String], timeout: Duration) -> CmdResult {
        if argv.is_empty() {
            return CmdResult {
                rc: 127,
                stdout: "command not found: ".to_string(),
                stderr: String::new(),
            };
        }
        match run_process(argv, timeout, None, None, false, None) {
            Err(e) => {
                let prog = &argv[0];
                let msg = if e.kind() == io::ErrorKind::NotFound {
                    format!("command not found: {prog}")
                } else {
                    format!("无法执行 {prog}：{e}")
                };
                CmdResult {
                    rc: 127,
                    stdout: msg,
                    stderr: String::new(),
                }
            }
            Ok(out) if out.timed_out => CmdResult {
                rc: 124,
                stdout: format!("timeout: {}", argv.join(" ")),
                stderr: String::new(),
            },
            Ok(out) => CmdResult {
                rc: out.rc.unwrap_or(-1),
                stdout: out.stdout,
                stderr: out.stderr,
            },
        }
    }
}

/// 底层进程执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    /// 正常退出时的退出码/信号；超时被杀死时为 `None`。
    pub rc: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// 启动子进程并收集 stdout/stderr，支持超时与进程组清理。
///
/// * 独立进程组：`setsid()`，因此子进程 pid 即 pgid，`kill(-pid, sig)` 可连同
///   它派生的 `sing-box` / `sleep` 一起清理。
/// * `term_grace = Some(grace)` 时，超时先发 `SIGTERM` 等 `grace`，再发 `SIGKILL`；
///   `None` 时直接 `SIGKILL` 整个进程组（`SystemRunner` 行为）。
/// * `env` + `clear_env` 控制环境：`clear_env=true` 时先清空再设置，对齐 Python
///   `Popen(env=...)` 的语义。
pub fn run_process(
    argv: &[String],
    timeout: Duration,
    env: Option<&[(String, String)]>,
    cwd: Option<&Path>,
    clear_env: bool,
    term_grace: Option<Duration>,
) -> io::Result<ProcessOutput> {
    if argv.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty argv"));
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if clear_env {
        cmd.env_clear();
    }
    if let Some(vars) = env {
        for (k, v) in vars {
            cmd.env(k, v);
        }
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    // SAFETY: pre_exec 闭包里只调用 async-signal-safe 的 setsid(2)。
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd.spawn()?;
    let pid = child.id() as i32;

    let (tx_out, rx_out) = mpsc::channel::<Vec<u8>>();
    let (tx_err, rx_err) = mpsc::channel::<Vec<u8>>();
    if let Some(mut p) = child.stdout.take() {
        thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            let _ = tx_out.send(buf);
        });
    } else {
        let _ = tx_out.send(Vec::new());
    }
    if let Some(mut p) = child.stderr.take() {
        thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            let _ = tx_err.send(buf);
        });
    } else {
        let _ = tx_err.send(Vec::new());
    }

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let mut status: Option<std::process::ExitStatus> = None;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                status = Some(st);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }

    if timed_out {
        kill_process_group(pid, &mut child, term_grace.unwrap_or(Duration::ZERO));
        // 给内核一点时间回收子进程，避免留下僵尸；即使仍未退出也不阻塞太久。
        let wait_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if Instant::now() >= wait_deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    }

    // 正常情况下子进程已退出，管道很快 EOF；给 5 秒兜底，防止被孙进程继承的管道卡死。
    let collect = |rx: mpsc::Receiver<Vec<u8>>| -> Vec<u8> {
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default()
    };
    let out = collect(rx_out);
    let err = collect(rx_err);

    let rc = if timed_out {
        None
    } else {
        status.map(status_code)
    };
    Ok(ProcessOutput {
        rc,
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
        timed_out,
    })
}

fn status_code(st: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    match st.code() {
        Some(c) => c,
        None => -st.signal().unwrap_or(0),
    }
}

fn kill_process_group(pid: i32, child: &mut std::process::Child, grace: Duration) {
    if pid <= 0 {
        let _ = child.kill();
        return;
    }
    if !grace.is_zero() {
        // SAFETY: killpg 等价于 kill(-pid, sig)，只对 setsid 出来的进程组生效。
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + grace;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
    }
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
}

/// 对应 `proxyctl.platform_os()`：darwin / linux / 其他小写。
pub fn platform_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        env::consts::OS
    }
}

/// 对应 `proxyctl.platform_arch()`：arm64 / x86_64 / 其他。
pub fn platform_arch() -> String {
    let arch = env::consts::ARCH;
    match arch {
        "aarch64" | "arm64" => "arm64".to_string(),
        "x86_64" | "amd64" | "x64" => "x86_64".to_string(),
        other => other.to_string(),
    }
}

/// 对应 `shutil.which(name)`：在 PATH 中查找可执行文件（或直接路径）。
pub fn has_cmd(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if name.contains('/') {
        return is_executable_file(Path::new(name));
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return true;
            }
        }
    }
    false
}

/// 文件存在、是普通文件且当前进程可执行（`access(X_OK)`）。
pub fn is_executable_file(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(st) => st.is_file() && access_x_ok(path),
        Err(_) => false,
    }
}

/// `access(path, X_OK) == 0`。
pub fn access_x_ok(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let c = match std::ffi::CString::new(path.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return false,
    };
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// 对应 `proxyctl.init_system()`。
pub fn init_system() -> &'static str {
    if platform_os() == "darwin" && has_cmd("launchctl") {
        "launchd"
    } else if has_cmd("systemctl") {
        "systemd"
    } else {
        "none"
    }
}

/// 当前进程是否以 root 运行（euid == 0）。
pub fn have_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// 当前真实 uid（`getuid()`）。
pub fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

/// 当前有效 uid（`geteuid()`）。
pub fn current_euid() -> u32 {
    unsafe { libc::geteuid() }
}

/// 当前真实 gid（`getgid()`）。
pub fn current_gid() -> u32 {
    unsafe { libc::getgid() }
}

/// 当前有效 gid（`getegid()`）。
pub fn current_egid() -> u32 {
    unsafe { libc::getegid() }
}

/// `/dev/console` 的属主 uid；为 0 或无法读取时返回 `None`。
///
/// macOS 上 `osascript ... with administrator privileges` 直接以 root 运行且不设
/// `SUDO_UID`，控制台会话属主是唯一可靠的安装发起者。
pub fn console_uid() -> Option<u32> {
    let meta = std::fs::metadata("/dev/console").ok()?;
    let uid = meta.uid();
    if uid == 0 {
        None
    } else {
        Some(uid)
    }
}

/// 安装者 uid：显式 `--uid` > 非零 `SUDO_UID` > `/dev/console` 属主 > 0。
pub fn installer_uid(explicit: Option<u32>) -> u32 {
    if let Some(u) = explicit {
        return u;
    }
    if let Ok(v) = env::var("SUDO_UID") {
        let v = v.trim();
        if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(u) = v.parse::<u32>() {
                if u != 0 {
                    return u;
                }
            }
        }
    }
    if let Some(u) = console_uid() {
        return u;
    }
    0
}

/// Linux：解析 `ip -o link show`，返回 `(ifname, ifindex)`，跳过 `lo`。
///
/// 用于 resolvectl per-link 操作以及把网卡名当作“网络服务名”。
pub fn linux_links(runner: &dyn CmdRunner) -> Vec<(String, u32)> {
    let res = runner.sh(&["ip", "-o", "link", "show"], Duration::from_secs(10));
    if res.rc != 0 {
        return Vec::new();
    }
    parse_linux_links(&res.combined())
}

/// 解析 `ip -o link show` 输出（独立出来便于单测）。
pub fn parse_linux_links(text: &str) -> Vec<(String, u32)> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\s*(\d+):\s*([^:@\s]+)").unwrap());
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(c) = re.captures(line) {
            let idx: u32 = c[1].parse().unwrap_or(0);
            let name = c[2].to_string();
            if name == "lo" || name.is_empty() {
                continue;
            }
            out.push((name, idx));
        }
    }
    out
}

/// Linux：解析 `ip route show default` 中的默认出口网卡名。
pub fn linux_default_iface(runner: &dyn CmdRunner) -> Option<String> {
    let res = runner.sh(&["ip", "route", "show", "default"], Duration::from_secs(10));
    if res.rc != 0 {
        return None;
    }
    parse_linux_default_iface(&res.combined())
}

pub fn parse_linux_default_iface(text: &str) -> Option<String> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\bdev\s+(\S+)").unwrap());
    re.captures(text).map(|c| c[1].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_linux_links_skips_lo() {
        let text = "1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536\n2: enp0s3: <BROADCAST,MULTICAST,UP> mtu 1500\n3: wlan0: <UP> mtu 1500\n";
        let links = parse_linux_links(text);
        assert_eq!(
            links,
            vec![("enp0s3".to_string(), 2), ("wlan0".to_string(), 3)]
        );
    }

    #[test]
    fn parse_default_iface() {
        let text = "default via 192.168.1.1 dev enp0s3 proto dhcp metric 100\n";
        assert_eq!(parse_linux_default_iface(text), Some("enp0s3".into()));
        assert_eq!(parse_linux_default_iface(""), None);
    }

    #[test]
    fn system_runner_timeout_kills_process_group() {
        // 只运行本地 sh/sleep，不碰任何系统状态；验证超时后整组被杀且迅速返回。
        let argv: Vec<String> = ["sh", "-c", "sleep 30 & wait"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let t0 = Instant::now();
        let res = SystemRunner.run_cmd(&argv, Duration::from_millis(150));
        let elapsed = t0.elapsed();
        assert_eq!(res.rc, 124);
        assert!(res.combined_trimmed().starts_with("timeout:"));
        assert!(elapsed < Duration::from_secs(5), "elapsed={elapsed:?}");
    }

    #[test]
    fn platform_helpers() {
        assert!(!platform_os().is_empty());
        assert!(!platform_arch().is_empty());
        if platform_os() == "darwin" {
            assert_eq!(init_system(), "launchd");
        } else {
            assert!(matches!(init_system(), "systemd" | "none"));
        }
        let _ = have_root();
        let _ = current_uid();
    }
}
