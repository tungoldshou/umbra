//! 特权助手 helperd：Unix socket 守护进程 + 客户端 + 安装/卸载/状态。
//!
//! 完整移植 `helperd.py`，但子进程执行的是原生 `proxyctl` 二进制，不再依赖 Python。
//!
//! 安全边界：
//! * root 只执行安装目录（默认 `/opt/proxyctl-helper`）下 root 拥有、不可组/他人写的副本；
//! * socket `0660 root:staff`，对端 uid 必须命中 `allowed_uids`（安装者 + root 0）；
//! * 命令白名单是 argv 的精确映射，多一个参数都是 `invalid`；
//! * 子进程注入 `SUDO_UID/SUDO_GID=对端 uid/gid`，`PROXYCTL_HOME=data_root`；
//! * `flock` 串行执行；`ping` 不占执行锁；
//! * 审计 JSONL（超过 2MB 原地截断保留后一半，不 rename 出 `.1`）；
//! * handback 用 `O_NOFOLLOW` + `dir_fd` 锚定，只处理普通文件、属主 root、硬链接数为 1。

use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use proxyctl_core::Paths;
use serde_json::{json, Map, Value};

use crate::platform::{
    access_x_ok, current_gid, current_uid, have_root, installer_uid, platform_os, CmdResult,
    CmdRunner, SystemRunner,
};
use crate::service;

pub use proxyctl_core::VERSION;

// --------------------------------------------------------------------------- 常量

pub const DEFAULT_SOCKET_PATH: &str = "/var/run/proxyctl-helper.sock";
pub const DEFAULT_LOCK_PATH: &str = "/var/run/proxyctl-helper.lock";
pub const DEFAULT_STATE_PATH: &str = "/var/db/proxyctl/helper.json";
pub const DEFAULT_AUDIT_LOG: &str = "/var/log/proxyctl-helper.log";
pub const DEFAULT_PLIST_PATH: &str = "/Library/LaunchDaemons/com.zc.proxyctl.helper.plist";
pub const DEFAULT_INSTALL_DIR: &str = "/opt/proxyctl-helper";
pub const LABEL: &str = "com.zc.proxyctl.helper";

pub const SOCKET_MODE: u32 = 0o660;
pub const STATE_DIR_MODE: u32 = 0o700;
pub const STATE_MODE: u32 = 0o600;
pub const AUDIT_MODE: u32 = 0o640;
pub const AUDIT_MAX: usize = 2 * 1024 * 1024;
pub const MAX_REQUEST: usize = 8 * 1024;
pub const MAX_CONN: usize = 8;

pub const READ_TIMEOUT: Duration = Duration::from_secs(5);
pub const EXEC_TIMEOUT: Duration = Duration::from_secs(180);
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
pub const PING_TIMEOUT: Duration = Duration::from_secs(2);
pub const INSTALL_WAIT: Duration = Duration::from_secs(5);

pub const E_FORBIDDEN: &str = "forbidden";
pub const E_INVALID: &str = "invalid";
pub const E_TOO_LARGE: &str = "too_large";
pub const E_TIMEOUT: &str = "timeout";
pub const E_BUSY: &str = "busy";
pub const E_EXEC: &str = "exec";
pub const E_INTERNAL: &str = "internal";

/// 命令白名单：命令名 → 允许的参数组合（argv 就是 `[cmd] + args`）。
///
/// 对应 Python `helperd.COMMANDS`（任务说明里的 `ALLOWED_COMMANDS`）：
/// `up` 只接受 `--tun`；`down` 不接受参数；`restart` 接受空 / `--tun` / `--no-tun`；
/// `dns` 只接受 `on`/`off`；`repair` 不接受参数；`doctor` 只接受 `--fix`。
pub const ALLOWED_COMMANDS: &[(&str, &[&[&str]])] = &[
    ("up", &[&["--tun"]]),
    ("down", &[&[]]),
    ("restart", &[&[], &["--tun"], &["--no-tun"]]),
    ("dns", &[&["on"], &["off"]]),
    ("repair", &[&[]]),
    ("doctor", &[&["--fix"]]),
];

/// 精确匹配白名单：返回完整 argv（`[cmd, ...args]`），不匹配返回 `None`。
pub fn resolve_command(cmd: &str, args: &[String]) -> Option<Vec<String>> {
    let (_, arg_sets) = ALLOWED_COMMANDS.iter().find(|(name, _)| *name == cmd)?;
    for allowed in *arg_sets {
        if allowed.len() == args.len()
            && allowed
                .iter()
                .zip(args.iter())
                .all(|(a, b)| *a == b.as_str())
        {
            let mut argv = vec![cmd.to_string()];
            argv.extend(args.iter().cloned());
            return Some(argv);
        }
    }
    None
}

// --------------------------------------------------------------------------- 配置

/// helperd 运行/测试配置。默认值对应生产路径；测试用 [`HelperConfig::sandbox`] 隔离。
#[derive(Debug, Clone)]
pub struct HelperConfig {
    /// 数据根目录（仓库/安装数据目录）。
    pub root: PathBuf,
    /// 存放 `proxyctl` 可执行文件的目录（生产为安装目录）。
    pub bin_dir: PathBuf,
    /// 受信任代码安装目录（默认 `/opt/proxyctl-helper`）。
    pub install_dir: PathBuf,
    pub socket_path: PathBuf,
    pub lock_path: PathBuf,
    pub state_path: PathBuf,
    pub audit_log: PathBuf,
    pub plist_path: PathBuf,
    pub exec_timeout: Duration,
    pub lock_timeout: Duration,
    pub read_timeout: Duration,
    pub ping_timeout: Duration,
    pub install_wait: Duration,
    pub audit_max: usize,
    pub max_request: usize,
    pub max_conn: usize,
    /// 测试钩子：跳过 root 属主/权限校验（生产必须为 false）。
    pub skip_trust_check: bool,
    /// 测试钩子：覆盖平台判定（`darwin` / `linux`）。
    pub platform_override: Option<String>,
}

impl Default for HelperConfig {
    fn default() -> Self {
        let root = Paths::detect().root().to_path_buf();
        let bin_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| root.clone());
        Self {
            root,
            bin_dir,
            install_dir: PathBuf::from(DEFAULT_INSTALL_DIR),
            socket_path: PathBuf::from(DEFAULT_SOCKET_PATH),
            lock_path: PathBuf::from(DEFAULT_LOCK_PATH),
            state_path: PathBuf::from(DEFAULT_STATE_PATH),
            audit_log: PathBuf::from(DEFAULT_AUDIT_LOG),
            plist_path: PathBuf::from(DEFAULT_PLIST_PATH),
            exec_timeout: EXEC_TIMEOUT,
            lock_timeout: LOCK_TIMEOUT,
            read_timeout: READ_TIMEOUT,
            ping_timeout: PING_TIMEOUT,
            install_wait: INSTALL_WAIT,
            audit_max: AUDIT_MAX,
            max_request: MAX_REQUEST,
            max_conn: MAX_CONN,
            skip_trust_check: false,
            platform_override: None,
        }
    }
}

impl HelperConfig {
    /// 构造完全落在 `dir` 下的沙箱配置；`root` 是数据根（假 proxyctl 所在目录）。
    pub fn sandbox(dir: &Path, root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            bin_dir: root.to_path_buf(),
            install_dir: dir.join("install"),
            socket_path: dir.join("helper.sock"),
            lock_path: dir.join("helper.lock"),
            state_path: dir.join("db").join("helper.json"),
            audit_log: dir.join("audit.log"),
            plist_path: dir.join("LaunchDaemons").join(format!("{LABEL}.plist")),
            exec_timeout: Duration::from_secs(10),
            lock_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(2),
            ping_timeout: Duration::from_secs(1),
            install_wait: Duration::from_secs(2),
            audit_max: AUDIT_MAX,
            max_request: MAX_REQUEST,
            max_conn: MAX_CONN,
            skip_trust_check: true,
            platform_override: None,
        }
    }

    pub fn platform(&self) -> String {
        self.platform_override
            .clone()
            .unwrap_or_else(|| platform_os().to_string())
    }
}

// --------------------------------------------------------------------------- 小工具

fn now_iso() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn json_u32(v: &Value) -> Option<u32> {
    match v {
        Value::Number(n) => n.as_u64().and_then(|x| u32::try_from(x).ok()),
        Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!(
            "'{}'",
            s.replace('\\', "\\\\").replace('\'', "\\'")
        ),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    py_repr(&Value::String(k.clone())),
                    py_repr(v)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn py_args_repr(args: &[String]) -> String {
    let arr: Vec<Value> = args.iter().map(|s| Value::String(s.clone())).collect();
    py_repr(&Value::Array(arr))
}

// --------------------------------------------------------------------------- 状态

/// 读取安装状态；读不到/损坏/非对象都返回空对象，绝不抛异常。
pub fn load_state(cfg: &HelperConfig) -> Value {
    let text = match fs::read_to_string(&cfg.state_path) {
        Ok(t) => t,
        Err(_) => return json!({}),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => v,
        _ => json!({}),
    }
}

/// 写 state：目录 0700、文件 0600，临时文件 + 原子替换。
pub fn save_state(cfg: &HelperConfig, state: &Value) -> io::Result<()> {
    if let Some(parent) = cfg.state_path.parent() {
        fs::create_dir_all(parent)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(STATE_DIR_MODE));
    }
    let fname = cfg
        .state_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "helper.json".to_string());
    let tmp = cfg.state_path.with_file_name(format!("{fname}.tmp"));
    let mut text = serde_json::to_string_pretty(state)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    text.push('\n');
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(STATE_MODE)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
    }
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(STATE_MODE));
    fs::rename(&tmp, &cfg.state_path)?;
    Ok(())
}

/// 从 state 计算可连接助手的 uid 集合：root(0) 永远在内 + state.allowed_uids。
pub fn allowed_uids_from_state(state: &Value) -> BTreeSet<u32> {
    let mut uids = BTreeSet::new();
    uids.insert(0);
    if let Some(arr) = state.get("allowed_uids").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(u) = json_u32(v) {
                uids.insert(u);
            }
        }
    }
    uids
}

/// 当前配置下允许连接助手的 uid 集合。
pub fn allowed_uids(cfg: &HelperConfig) -> BTreeSet<u32> {
    allowed_uids_from_state(&load_state(cfg))
}

/// 合并白名单：保留旧 uid，把本次安装者并进去，返回升序列表。
pub fn merge_uids(state: &Value, uid: Option<u32>) -> Vec<u32> {
    let mut uids = BTreeSet::new();
    if let Some(arr) = state.get("allowed_uids").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(u) = json_u32(v) {
                uids.insert(u);
            }
        }
    }
    if let Some(u) = uid {
        uids.insert(u);
    }
    uids.into_iter().collect()
}

/// 数据根目录：state.root 存在且是目录则用它，否则退回 `cfg.root`。
pub fn data_root(cfg: &HelperConfig) -> PathBuf {
    if let Some(r) = load_state(cfg).get("root").and_then(|v| v.as_str()) {
        if !r.is_empty() {
            let p = PathBuf::from(r);
            if p.is_dir() {
                return p;
            }
        }
    }
    cfg.root.clone()
}

// --------------------------------------------------------------------------- 审计

static AUDIT_LOCK: Mutex<()> = Mutex::new(());

/// 写一条审计 JSONL。任何 IO 错误都吞掉，不能影响特权操作本身。
pub fn audit(
    cfg: &HelperConfig,
    peer_uid: i32,
    cmd: &str,
    args: &[String],
    ok: bool,
    code: Value,
    ms: i64,
    error: &str,
) {
    let mut rec = Map::new();
    rec.insert("ts".to_string(), json!(now_iso()));
    rec.insert("peer_uid".to_string(), json!(peer_uid));
    rec.insert("cmd".to_string(), json!(cmd));
    rec.insert("args".to_string(), json!(args));
    rec.insert("ok".to_string(), json!(ok));
    rec.insert("code".to_string(), code);
    rec.insert("ms".to_string(), json!(ms));
    if !error.is_empty() {
        rec.insert("error".to_string(), json!(error));
    }
    let mut line = serde_json::to_string(&Value::Object(rec)).unwrap_or_default();
    line.push('\n');
    let _guard = AUDIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(md) = fs::metadata(&cfg.audit_log) {
        if md.len() as usize > cfg.audit_max {
            let _ = rotate_audit(cfg);
        }
    }
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(AUDIT_MODE)
        .open(&cfg.audit_log)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

fn rotate_audit(cfg: &HelperConfig) -> io::Result<()> {
    let keep = cfg.audit_max / 2;
    let mut data = Vec::new();
    {
        let mut f = fs::File::open(&cfg.audit_log)?;
        let len = f.metadata()?.len();
        let start = len.saturating_sub(keep as u64);
        f.seek(SeekFrom::Start(start))?;
        f.read_to_end(&mut data)?;
    }
    let tail = match data.iter().position(|b| *b == b'\n') {
        Some(pos) => data[pos + 1..].to_vec(),
        None => data,
    };
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(AUDIT_MODE)
        .open(&cfg.audit_log)?;
    f.write_all(&tail)?;
    let _ = fs::set_permissions(&cfg.audit_log, fs::Permissions::from_mode(AUDIT_MODE));
    Ok(())
}

// --------------------------------------------------------------------------- 执行锁

/// 持有即占用执行 flock；drop 关闭 fd 释放锁。
pub struct ExecLock {
    _file: fs::File,
}

/// 非阻塞 flock 轮询直到 `timeout`；超时返回 `None`。
pub fn acquire_exec_lock(cfg: &HelperConfig, timeout: Duration) -> Option<ExecLock> {
    if let Some(parent) = cfg.lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&cfg.lock_path)
        .ok()?;
    let fd = file.as_raw_fd();
    let deadline = Instant::now() + timeout;
    loop {
        let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Some(ExecLock { _file: file });
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

// --------------------------------------------------------------------------- 可信二进制与子进程

/// root 将要执行的文件必须属主 root、不可被组/其他人写、可执行。
pub fn trusted_bin(path: &Path) -> bool {
    let md = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if !md.file_type().is_file() {
        return false;
    }
    md.uid() == 0 && (md.mode() & 0o022) == 0 && access_x_ok(path)
}

/// 子进程环境：SUDO_UID/SUDO_GID 让 proxyctl 把 root 写出的文件交还对端用户。
pub fn child_env(cfg: &HelperConfig, peer_uid: u32, peer_gid: u32) -> Vec<(String, String)> {
    let mut env = vec![
        (
            "PATH".to_string(),
            "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin".to_string(),
        ),
        ("HOME".to_string(), "/var/root".to_string()),
        (
            "PROXYCTL_HOME".to_string(),
            data_root(cfg).to_string_lossy().into_owned(),
        ),
        ("SUDO_UID".to_string(), peer_uid.to_string()),
        ("SUDO_GID".to_string(), peer_gid.to_string()),
        ("LANG".to_string(), "en_US.UTF-8".to_string()),
        ("LC_ALL".to_string(), "en_US.UTF-8".to_string()),
    ];
    // 受信任的内核二进制：与 proxyctl:core_path() 约定一致，只指向 root 拥有、
    // 不可写、非符号链接的副本；校验不过就不设，让 proxyctl 自己回退。
    let trusted_core = cfg.install_dir.join("bin").join("sing-box");
    if let Ok(md) = fs::symlink_metadata(&trusted_core) {
        if md.file_type().is_file()
            && (cfg.skip_trust_check || trusted_bin(&trusted_core))
        {
            env.push((
                "PROXYCTL_TRUSTED_CORE".to_string(),
                trusted_core.to_string_lossy().into_owned(),
            ));
        }
    }
    env
}

/// proxyctl 进程起不来（路径不对、权限不对、代码副本不可信）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnError(pub String);

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SpawnError {}

/// 子进程执行结果；`rc == None` 表示超时被杀。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub rc: Option<i32>,
    pub out: String,
    pub err: String,
    pub ms: i64,
}

/// 以对端的身份语义执行白名单里的固定 argv（原生二进制，不经过 shell）。
pub fn run_command(
    cfg: &HelperConfig,
    argv: &[String],
    peer_uid: u32,
    peer_gid: u32,
    timeout: Duration,
) -> Result<CommandOutput, SpawnError> {
    let script = cfg.bin_dir.join("proxyctl");
    if !cfg.skip_trust_check && !trusted_bin(&script) {
        return Err(SpawnError(format!(
            "proxyctl 代码副本不可信：{}（属主须为 root，且不可组/他人写）",
            script.display()
        )));
    }
    let mut full: Vec<String> = vec![script.to_string_lossy().into_owned()];
    full.extend(argv.iter().cloned());
    let env = child_env(cfg, peer_uid, peer_gid);
    let cwd = data_root(cfg);
    let t0 = Instant::now();
    let po = crate::platform::run_process(
        &full,
        timeout,
        Some(&env),
        Some(&cwd),
        true,
        Some(Duration::from_secs(3)),
    )
    .map_err(|e| SpawnError(format!("无法启动 proxyctl：{e}")))?;
    let ms = t0.elapsed().as_millis() as i64;
    let rc = if po.timed_out { None } else { po.rc };
    Ok(CommandOutput {
        rc,
        out: po.stdout,
        err: po.stderr,
        ms,
    })
}

// --------------------------------------------------------------------------- handback

/// 把 root 写出的文件交还给发起者，返回实际交接条目数。
///
/// 安全要点：`runtime` 用 `O_DIRECTORY|O_NOFOLLOW` 打开，后续 `fstatat`/`fchownat`
/// 全部通过 `dir_fd` 锚定；只处理普通文件、属主为 root、硬链接数为 1。
pub fn handback(cfg: &HelperConfig, peer_uid: u32, peer_gid: u32) -> usize {
    handback_with_owner_and(cfg, peer_uid, peer_gid, 0, |name, uid, gid, dir_fd| unsafe {
        let rc = match dir_fd {
            Some(fd) => libc::fchownat(
                fd,
                name.as_ptr(),
                uid,
                gid,
                libc::AT_SYMLINK_NOFOLLOW,
            ),
            None => libc::lchown(name.as_ptr(), uid, gid),
        };
        rc == 0
    })
}

/// 可注入属主判定与 chown 回调的 handback 实现（供测试验证不变量，无需 root）。
pub fn handback_with_owner_and<F>(
    cfg: &HelperConfig,
    peer_uid: u32,
    peer_gid: u32,
    owner_uid: u32,
    mut chown: F,
) -> usize
where
    F: FnMut(&CStr, u32, u32, Option<RawFd>) -> bool,
{
    if peer_uid == 0 {
        return 0;
    }
    let uid = peer_uid;
    let gid = peer_gid;
    let mut n = 0usize;
    let data = data_root(cfg);
    let runtime = data.join("runtime");
    let rt_c = match CString::new(runtime.to_string_lossy().as_bytes()) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    let dfd = unsafe {
        libc::open(
            rt_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dfd >= 0 {
        unsafe {
            let dir = libc::fdopendir(dfd);
            if !dir.is_null() {
                loop {
                    let ent = libc::readdir(dir);
                    if ent.is_null() {
                        break;
                    }
                    let name_ptr = (*ent).d_name.as_ptr();
                    if CStr::from_ptr(name_ptr).to_bytes() == b"." {
                        continue;
                    }
                    if CStr::from_ptr(name_ptr).to_bytes() == b".." {
                        continue;
                    }
                    let mut st: libc::stat = std::mem::zeroed();
                    if libc::fstatat(dfd, name_ptr, &mut st, libc::AT_SYMLINK_NOFOLLOW) != 0 {
                        continue;
                    }
                    let is_reg = (st.st_mode & libc::S_IFMT) == libc::S_IFREG;
                    if !is_reg || st.st_uid as u32 != owner_uid || st.st_nlink as u64 != 1 {
                        continue;
                    }
                    let cname = CStr::from_ptr(name_ptr);
                    if chown(cname, uid, gid, Some(dfd)) {
                        n += 1;
                    }
                }
                libc::closedir(dir);
            } else {
                libc::close(dfd);
            }
        }
    }

    let nodes = data.join("nodes.json");
    if let Ok(cnodes) = CString::new(nodes.to_string_lossy().as_bytes()) {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::lstat(cnodes.as_ptr(), &mut st) } == 0 {
            let is_reg = (st.st_mode & libc::S_IFMT) == libc::S_IFREG;
            if is_reg && st.st_uid as u32 == owner_uid && st.st_nlink as u64 == 1 {
                if chown(&cnodes, uid, gid, None) {
                    n += 1;
                }
            }
        }
    }
    n
}

// --------------------------------------------------------------------------- 协议

/// 助手响应：成功执行（ok 可能为 false，例如 doctor 检出问题）或助手自身拒绝/失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperReply {
    Success {
        ok: bool,
        code: i32,
        out: String,
        err: String,
        ms: i64,
        version: Option<String>,
    },
    Failure {
        error: String,
        code: String,
    },
}

impl HelperReply {
    pub fn fail(code: &str, text: impl Into<String>) -> Self {
        HelperReply::Failure {
            error: text.into(),
            code: code.to_string(),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            HelperReply::Success {
                ok,
                code,
                out,
                err,
                ms,
                version,
            } => {
                let mut m = Map::new();
                m.insert("ok".to_string(), json!(ok));
                m.insert("code".to_string(), json!(code));
                m.insert("out".to_string(), json!(out));
                m.insert("err".to_string(), json!(err));
                m.insert("ms".to_string(), json!(ms));
                if let Some(v) = version {
                    m.insert("version".to_string(), json!(v));
                }
                Value::Object(m)
            }
            HelperReply::Failure { error, code } => {
                let mut m = Map::new();
                m.insert("ok".to_string(), json!(false));
                m.insert("error".to_string(), json!(error));
                m.insert("code".to_string(), json!(code));
                Value::Object(m)
            }
        }
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let ok = obj.get("ok")?.as_bool()?;
        if let Some(code) = obj.get("code").and_then(|c| c.as_i64()) {
            let out = obj
                .get("out")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let err = obj
                .get("err")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let ms = obj.get("ms").and_then(|x| x.as_i64()).unwrap_or(0);
            let version = obj
                .get("version")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            Some(HelperReply::Success {
                ok,
                code: code as i32,
                out,
                err,
                ms,
                version,
            })
        } else {
            let error = obj
                .get("error")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let code = obj
                .get("code")
                .map(|x| match x {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            Some(HelperReply::Failure { error, code })
        }
    }

    /// 响应里的 `ok` 字段。
    pub fn is_ok(&self) -> bool {
        match self {
            HelperReply::Success { ok, .. } => *ok,
            HelperReply::Failure { .. } => false,
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            HelperReply::Failure { error, .. } => Some(error),
            HelperReply::Success { .. } => None,
        }
    }

    pub fn version(&self) -> Option<&str> {
        match self {
            HelperReply::Success { version, .. } => version.as_deref(),
            HelperReply::Failure { .. } => None,
        }
    }

    /// 写进审计的 `code`：成功执行是退出码数字，助手拒绝是短标识字符串。
    pub fn audit_code(&self) -> Value {
        match self {
            HelperReply::Success { code, .. } => json!(code),
            HelperReply::Failure { code, .. } => json!(code),
        }
    }

    pub fn is_error_code(&self, code: &str) -> bool {
        matches!(self, HelperReply::Failure { code: c, .. } if c == code)
    }
}

/// 对应 `_fail_text`：按错误码取默认中文提示。
pub fn fail_text(cfg: &HelperConfig, code: &str) -> String {
    match code {
        E_FORBIDDEN => "当前用户不在助手白名单".to_string(),
        E_INVALID => "请求不合法".to_string(),
        E_TOO_LARGE => format!("请求超过 {}KB", cfg.max_request / 1024),
        E_TIMEOUT => format!(
            "命令执行超时（{}s）已终止",
            cfg.exec_timeout.as_secs()
        ),
        E_BUSY => "助手正忙（上一个操作未结束），稍后重试".to_string(),
        E_EXEC => "无法启动 proxyctl".to_string(),
        E_INTERNAL => "助手内部错误".to_string(),
        _ => "助手拒绝执行".to_string(),
    }
}

/// 处理一条请求（不碰 socket，可单测）：鉴权 → 解析 → 白名单 → flock → 执行 → 审计。
pub fn process_request(
    cfg: &HelperConfig,
    raw: &[u8],
    peer_uid: u32,
    peer_gid: u32,
) -> HelperReply {
    let t0 = Instant::now();
    let done = |reply: HelperReply, cmd: &str, args: &[String]| -> HelperReply {
        let ms = t0.elapsed().as_millis() as i64;
        audit(
            cfg,
            peer_uid as i32,
            cmd,
            args,
            reply.is_ok(),
            reply.audit_code(),
            ms,
            reply.error().unwrap_or(""),
        );
        reply
    };
    let rec_cmd = "?";
    let rec_args: Vec<String> = Vec::new();

    // 鉴权在 JSON 解析之前：未授权用户连"请求格式对不对"都不该探测到。
    if !allowed_uids(cfg).contains(&peer_uid) {
        return done(
            HelperReply::fail(
                E_FORBIDDEN,
                format!("当前用户（uid {peer_uid}）不在助手白名单"),
            ),
            rec_cmd,
            &rec_args,
        );
    }
    let req: Value = match std::str::from_utf8(raw)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    {
        Some(v) => v,
        None => {
            return done(
                HelperReply::fail(E_INVALID, "请求不是合法 JSON"),
                rec_cmd,
                &rec_args,
            )
        }
    };
    let obj = match req.as_object() {
        Some(o) => o,
        None => {
            return done(
                HelperReply::fail(E_INVALID, "请求必须是 JSON 对象"),
                rec_cmd,
                &rec_args,
            )
        }
    };
    let v_ok = matches!(obj.get("v"), Some(Value::Number(n)) if n.as_f64() == Some(1.0));
    if !v_ok {
        let v = obj.get("v").unwrap_or(&Value::Null);
        return done(
            HelperReply::fail(
                E_INVALID,
                format!("不支持的协议版本：{}", py_repr(v)),
            ),
            rec_cmd,
            &rec_args,
        );
    }
    let cmd = match obj.get("cmd").and_then(|v| v.as_str()) {
        Some(c) if !c.is_empty() => c.to_string(),
        _ => {
            return done(
                HelperReply::fail(E_INVALID, "缺少 cmd"),
                rec_cmd,
                &rec_args,
            )
        }
    };
    let args: Vec<String> = match obj.get("args") {
        None => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            let mut all_str = true;
            for a in arr {
                match a.as_str() {
                    Some(s) => out.push(s.to_string()),
                    None => {
                        all_str = false;
                        break;
                    }
                }
            }
            if !all_str {
                return done(
                    HelperReply::fail(E_INVALID, "args 必须是字符串数组"),
                    &cmd,
                    &rec_args,
                );
            }
            out
        }
        Some(_) => {
            return done(
                HelperReply::fail(E_INVALID, "args 必须是字符串数组"),
                &cmd,
                &rec_args,
            )
        }
    };

    if cmd == "ping" {
        return done(
            HelperReply::Success {
                ok: true,
                code: 0,
                out: "pong".to_string(),
                err: String::new(),
                ms: 0,
                version: Some(VERSION.to_string()),
            },
            &cmd,
            &args,
        );
    }

    if !ALLOWED_COMMANDS.iter().any(|(name, _)| *name == cmd) {
        return done(
            HelperReply::fail(E_INVALID, format!("命令不在白名单：{cmd}")),
            &cmd,
            &args,
        );
    }
    let argv = match resolve_command(&cmd, &args) {
        Some(a) => a,
        None => {
            return done(
                HelperReply::fail(
                    E_INVALID,
                    format!("{cmd} 不接受这些参数：{}", py_args_repr(&args)),
                ),
                &cmd,
                &args,
            )
        }
    };

    let lock = match acquire_exec_lock(cfg, cfg.lock_timeout) {
        Some(l) => l,
        None => {
            return done(
                HelperReply::fail(E_BUSY, fail_text(cfg, E_BUSY)),
                &cmd,
                &args,
            )
        }
    };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_command(cfg, &argv, peer_uid, peer_gid, cfg.exec_timeout)
    }));
    let reply = match result {
        Ok(Err(SpawnError(msg))) => HelperReply::fail(E_EXEC, msg),
        Ok(Ok(out)) => {
            handback(cfg, peer_uid, peer_gid);
            match out.rc {
                None => HelperReply::fail(
                    E_TIMEOUT,
                    format!("{}：{cmd}", fail_text(cfg, E_TIMEOUT)),
                ),
                Some(rc) => HelperReply::Success {
                    ok: cmd == "doctor" || rc == 0,
                    code: rc,
                    out: out.out,
                    err: out.err,
                    ms: out.ms,
                    version: None,
                },
            }
        }
        Err(_) => {
            handback(cfg, peer_uid, peer_gid);
            HelperReply::fail(E_INTERNAL, "助手内部错误（panic）")
        }
    };
    drop(lock);
    done(reply, &cmd, &args)
}

// --------------------------------------------------------------------------- 对端身份

/// 对端 `(uid, gid)`。拿不到返回 `None` —— 绝不"拿不到就当 root"。
#[cfg(target_os = "macos")]
pub fn peer_ids(fd: RawFd) -> Option<(u32, u32)> {
    // 优先 getpeereid()。
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    let rc = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
    if rc == 0 {
        return Some((uid as u32, gid as u32));
    }
    // 回退：SOL_LOCAL(0) / LOCAL_PEERCRED(0x001) → struct xucred（76 字节）。
    #[repr(C)]
    struct Xucred {
        cr_version: u32,
        cr_uid: u32,
        cr_ngroups: i16,
        _pad: [u8; 2],
        cr_groups: [u32; 16],
    }
    let mut xu = std::mem::MaybeUninit::<Xucred>::zeroed();
    let mut len = std::mem::size_of::<Xucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            0,
            0x001,
            xu.as_mut_ptr() as *mut libc::c_void,
            &mut len,
        )
    };
    if rc == 0 && len as usize >= 12 {
        let x = unsafe { xu.assume_init() };
        return Some((x.cr_uid, x.cr_groups[0]));
    }
    None
}

/// Linux：`SO_PEERCRED` → struct ucred（12 字节）。
#[cfg(target_os = "linux")]
pub fn peer_ids(fd: RawFd) -> Option<(u32, u32)> {
    #[repr(C)]
    struct Ucred {
        pid: i32,
        uid: u32,
        gid: u32,
    }
    let mut cred = std::mem::MaybeUninit::<Ucred>::zeroed();
    let mut len = std::mem::size_of::<Ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            cred.as_mut_ptr() as *mut libc::c_void,
            &mut len,
        )
    };
    if rc == 0 && len as usize >= 12 {
        let c = unsafe { cred.assume_init() };
        return Some((c.uid, c.gid));
    }
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn peer_ids(_fd: RawFd) -> Option<(u32, u32)> {
    None
}

// --------------------------------------------------------------------------- 读一行

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadLineError {
    Timeout,
    TooLarge,
    Eof,
    Io,
}

/// 从 fd 读一行 NDJSON（不含 `\n`）。超过 `limit` 立即 `TooLarge`，先于换行判断。
pub fn read_line_fd(fd: RawFd, limit: usize) -> Result<Vec<u8>, ReadLineError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = unsafe {
            libc::recv(
                fd,
                chunk.as_mut_ptr() as *mut libc::c_void,
                chunk.len(),
                0,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(e) if e == libc::EINTR => continue,
                Some(e) if e == libc::EAGAIN || e == libc::EWOULDBLOCK => {
                    return Err(ReadLineError::Timeout)
                }
                _ => return Err(ReadLineError::Io),
            }
        }
        if n == 0 {
            return Err(ReadLineError::Eof);
        }
        buf.extend_from_slice(&chunk[..n as usize]);
        if let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line = buf[..pos].to_vec();
            if line.len() > limit {
                return Err(ReadLineError::TooLarge);
            }
            return Ok(line);
        }
        if buf.len() > limit {
            return Err(ReadLineError::TooLarge);
        }
    }
}

// --------------------------------------------------------------------------- 客户端

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub running: bool,
    pub resp: Option<HelperReply>,
    pub why: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("连接/读写助手失败：{0}")]
    Io(#[from] io::Error),
    #[error("响应不是合法 JSON：{0}")]
    Json(String),
    #[error("响应格式不对")]
    Protocol,
}

#[derive(Debug, Clone)]
pub struct HelperClient {
    pub socket_path: PathBuf,
    pub timeout: Duration,
}

impl HelperClient {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            timeout: PING_TIMEOUT,
        }
    }

    pub fn with_timeout(socket_path: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            socket_path: socket_path.into(),
            timeout,
        }
    }

    pub fn probe(&self) -> ProbeResult {
        probe_with(&self.socket_path, self.timeout)
    }

    pub fn call(&self, cmd: &str, args: &[String]) -> Result<HelperReply, ClientError> {
        self.call_timeout(cmd, args, self.timeout)
    }

    pub fn call_timeout(
        &self,
        cmd: &str,
        args: &[String],
        timeout: Duration,
    ) -> Result<HelperReply, ClientError> {
        let mut data = serde_json::to_vec(&json!({"v": 1, "cmd": cmd, "args": args}))
            .unwrap_or_default();
        data.push(b'\n');
        match self.call_raw(&data, timeout)? {
            Some(r) => Ok(r),
            None => Err(ClientError::Protocol),
        }
    }

    /// 发送原始请求字节并读取一行响应；连接关闭且无响应返回 `Ok(None)`。
    pub fn call_raw(
        &self,
        data: &[u8],
        timeout: Duration,
    ) -> Result<Option<HelperReply>, ClientError> {
        let mut stream = UnixStream::connect(&self.socket_path)?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        // 大请求可能在助手回 too_large 并关闭后触发 EPIPE；忽略写错误继续读响应。
        let _ = stream.write_all(data);
        let line = read_client_line(&mut stream, 4 * 1024 * 1024)?;
        if line.is_empty() {
            return Ok(None);
        }
        let text = std::str::from_utf8(&line)
            .map_err(|e| ClientError::Json(e.to_string()))?;
        let val: Value =
            serde_json::from_str(text).map_err(|e| ClientError::Json(e.to_string()))?;
        match HelperReply::from_json(&val) {
            Some(r) => Ok(Some(r)),
            None => Err(ClientError::Protocol),
        }
    }
}

fn read_client_line(stream: &mut UnixStream, limit: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.contains(&b'\n') || buf.len() > limit {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let end = buf
        .iter()
        .position(|b| *b == b'\n')
        .unwrap_or(buf.len());
    buf.truncate(end);
    Ok(buf)
}

/// 连 socket 发 ping，判断助手是否活着以及当前 uid 是否有权限。
pub fn probe_with(socket_path: &Path, timeout: Duration) -> ProbeResult {
    if !socket_path.exists() {
        return ProbeResult {
            running: false,
            resp: None,
            why: "socket 不存在".to_string(),
        };
    }
    let mut stream = match UnixStream::connect(socket_path) {
        Ok(s) => s,
        Err(e) => {
            return ProbeResult {
                running: false,
                resp: None,
                why: e.to_string(),
            }
        }
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    if let Err(e) = stream.write_all(b"{\"v\":1,\"cmd\":\"ping\",\"args\":[]}\n") {
        return ProbeResult {
            running: false,
            resp: None,
            why: e.to_string(),
        };
    }
    let line = match read_client_line(&mut stream, 4 * 1024 * 1024) {
        Ok(l) => l,
        Err(e) => {
            return ProbeResult {
                running: false,
                resp: None,
                why: e.to_string(),
            }
        }
    };
    if line.iter().all(|b| b.is_ascii_whitespace()) {
        return ProbeResult {
            running: false,
            resp: None,
            why: "助手没有响应".to_string(),
        };
    }
    let val: Value = match std::str::from_utf8(&line)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    {
        Some(v) => v,
        None => {
            return ProbeResult {
                running: false,
                resp: None,
                why: "响应不是合法 JSON".to_string(),
            }
        }
    };
    if !val.is_object() {
        return ProbeResult {
            running: false,
            resp: None,
            why: "响应格式不对".to_string(),
        };
    }
    let reply = match HelperReply::from_json(&val) {
        Some(r) => r,
        None => {
            return ProbeResult {
                running: false,
                resp: None,
                why: "响应格式不对".to_string(),
            }
        }
    };
    if reply.is_ok() {
        return ProbeResult {
            running: true,
            resp: Some(reply),
            why: String::new(),
        };
    }
    if reply.is_error_code(E_FORBIDDEN) {
        return ProbeResult {
            running: true,
            resp: Some(reply),
            why: "forbidden".to_string(),
        };
    }
    let why = reply
        .error()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    ProbeResult {
        running: false,
        resp: Some(reply),
        why,
    }
}

// --------------------------------------------------------------------------- socket 服务

#[derive(Debug)]
pub enum BindError {
    AlreadyRunning(PathBuf),
    Io { path: PathBuf, source: io::Error },
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BindError::AlreadyRunning(p) => {
                write!(f, "另一个助手实例已在运行：{}", p.display())
            }
            BindError::Io { path, source } => {
                write!(f, "无法监听 {}：{source}", path.display())
            }
        }
    }
}

impl std::error::Error for BindError {}

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_signal as extern "C" fn(libc::c_int) as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

fn send_reply(stream: &mut UnixStream, reply: &HelperReply) {
    let mut data = serde_json::to_vec(&reply.to_json()).unwrap_or_default();
    data.push(b'\n');
    let _ = stream.write_all(&data);
}

fn handle_connection(cfg: &HelperConfig, mut stream: UnixStream, peer_uid: u32, peer_gid: u32) {
    match read_line_fd(stream.as_raw_fd(), cfg.max_request) {
        Ok(raw) => {
            let reply = process_request(cfg, &raw, peer_uid, peer_gid);
            send_reply(&mut stream, &reply);
        }
        Err(ReadLineError::TooLarge) => {
            send_reply(
                &mut stream,
                &HelperReply::fail(E_TOO_LARGE, fail_text(cfg, E_TOO_LARGE)),
            );
            audit(
                cfg,
                peer_uid as i32,
                "?",
                &[],
                false,
                json!(E_TOO_LARGE),
                0,
                "too_large",
            );
        }
        Err(ReadLineError::Timeout) => {
            send_reply(
                &mut stream,
                &HelperReply::fail(
                    E_TIMEOUT,
                    format!("读取请求超时（{}s）", cfg.read_timeout.as_secs()),
                ),
            );
            audit(
                cfg,
                peer_uid as i32,
                "?",
                &[],
                false,
                json!(E_TIMEOUT),
                0,
                "read_timeout",
            );
        }
        Err(ReadLineError::Eof) | Err(ReadLineError::Io) => {}
    }
}

struct GateGuard(Arc<AtomicUsize>);

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// socket 服务：监听 → 每连接一线程 → 鉴权/解析/串行执行。
pub struct HelperServer {
    cfg: HelperConfig,
    listener: UnixListener,
    stop: Arc<AtomicBool>,
    gate: Arc<AtomicUsize>,
    socket_owned: bool,
}

impl HelperServer {
    /// 绑定 socket：已有活着的助手则拒绝；死 socket 自动清理。
    pub fn bind(cfg: HelperConfig) -> Result<Self, BindError> {
        if let Some(parent) = cfg.socket_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if cfg.socket_path.exists() {
            if probe_with(&cfg.socket_path, Duration::from_secs(1)).running {
                return Err(BindError::AlreadyRunning(cfg.socket_path.clone()));
            }
            let _ = fs::remove_file(&cfg.socket_path);
        }
        let listener = UnixListener::bind(&cfg.socket_path).map_err(|e| BindError::Io {
            path: cfg.socket_path.clone(),
            source: e,
        })?;
        if let Err(e) = fs::set_permissions(
            &cfg.socket_path,
            fs::Permissions::from_mode(SOCKET_MODE),
        ) {
            let _ = fs::remove_file(&cfg.socket_path);
            return Err(BindError::Io {
                path: cfg.socket_path.clone(),
                source: e,
            });
        }
        // 组必须是 staff：GUI 用户在 staff 组里，0660 root:staff 才连得上。
        if let Ok(cpath) = CString::new(cfg.socket_path.to_string_lossy().as_bytes()) {
            unsafe {
                let name = CString::new("staff").unwrap();
                let gr = libc::getgrnam(name.as_ptr());
                if !gr.is_null() {
                    let _ = libc::chown(cpath.as_ptr(), 0, (*gr).gr_gid);
                }
            }
        }
        listener.set_nonblocking(true).map_err(|e| BindError::Io {
            path: cfg.socket_path.clone(),
            source: e,
        })?;
        Ok(Self {
            cfg,
            listener,
            stop: Arc::new(AtomicBool::new(false)),
            gate: Arc::new(AtomicUsize::new(0)),
            socket_owned: true,
        })
    }

    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    pub fn socket_path(&self) -> &Path {
        &self.cfg.socket_path
    }

    /// 当前占用并发槽位的连接数。
    pub fn active_connections(&self) -> usize {
        self.gate.load(Ordering::SeqCst)
    }

    /// 停止服务并清理 socket 文件。
    pub fn close(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if self.socket_owned {
            self.socket_owned = false;
            let _ = fs::remove_file(&self.cfg.socket_path);
        }
    }

    /// 前台事件循环，直到 stop 标志 / SIGTERM / SIGINT。
    pub fn serve_forever(&mut self) {
        while !self.stop.load(Ordering::SeqCst) && !SIGNAL_STOP.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    self.handle_accepted(stream);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    if self.stop.load(Ordering::SeqCst) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
        self.close();
    }

    fn handle_accepted(&self, mut stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(self.cfg.read_timeout));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        // 身份鉴定必须在占用并发槽位之前：未授权用户不能用空连接占满 gate。
        let peer = peer_ids(stream.as_raw_fd());
        let (peer_uid, peer_gid) = match peer {
            Some(p) => p,
            None => {
                send_reply(
                    &mut stream,
                    &HelperReply::fail(E_FORBIDDEN, "无法确认连接方身份"),
                );
                audit(
                    &self.cfg,
                    -1,
                    "?",
                    &[],
                    false,
                    json!(E_FORBIDDEN),
                    0,
                    "no_peer_cred",
                );
                return;
            }
        };
        if !allowed_uids(&self.cfg).contains(&peer_uid) {
            send_reply(
                &mut stream,
                &HelperReply::fail(
                    E_FORBIDDEN,
                    format!("当前用户（uid {peer_uid}）不在助手白名单"),
                ),
            );
            audit(
                &self.cfg,
                peer_uid as i32,
                "?",
                &[],
                false,
                json!(E_FORBIDDEN),
                0,
                "uid_not_allowed",
            );
            return;
        }
        let mut cur = self.gate.load(Ordering::SeqCst);
        loop {
            if cur >= self.cfg.max_conn {
                send_reply(
                    &mut stream,
                    &HelperReply::fail(E_BUSY, "助手正忙（并发连接过多）"),
                );
                return;
            }
            match self.gate.compare_exchange(
                cur,
                cur + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        let cfg = self.cfg.clone();
        let gate = self.gate.clone();
        thread::spawn(move || {
            let _guard = GateGuard(gate);
            handle_connection(&cfg, stream, peer_uid, peer_gid);
        });
    }
}

impl Drop for HelperServer {
    fn drop(&mut self) {
        if self.socket_owned {
            self.socket_owned = false;
            let _ = fs::remove_file(&self.cfg.socket_path);
        }
    }
}

// --------------------------------------------------------------------------- 安装 / 卸载 / 状态

/// 收集命令输出，便于测试断言而不污染真实 stdout/stderr。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn ok(&mut self, msg: impl AsRef<str>) {
        self.stdout.push_str("✔ ");
        self.stdout.push_str(msg.as_ref());
        self.stdout.push('\n');
    }
    pub fn warn(&mut self, msg: impl AsRef<str>) {
        self.stdout.push_str("! ");
        self.stdout.push_str(msg.as_ref());
        self.stdout.push('\n');
    }
    pub fn info(&mut self, msg: impl AsRef<str>) {
        self.stdout.push_str("· ");
        self.stdout.push_str(msg.as_ref());
        self.stdout.push('\n');
    }
    pub fn err(&mut self, msg: impl AsRef<str>) {
        self.stderr.push_str("✘ ");
        self.stderr.push_str(msg.as_ref());
        self.stderr.push('\n');
    }
    pub fn hint(&mut self, msg: impl AsRef<str>) {
        self.stderr.push_str("· ");
        self.stderr.push_str(msg.as_ref());
        self.stderr.push('\n');
    }
    pub fn flush(&self) {
        print!("{}", self.stdout);
        eprint!("{}", self.stderr);
    }
}

/// 安装时复制出来的二进制信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallCopy {
    pub bin: PathBuf,
    pub old: Option<PathBuf>,
}

/// 安装/卸载/状态/自检的可注入操作；生产用 [`SystemOps`]，测试用 mock。
pub trait HelperOps: Send + Sync {
    fn is_root(&self) -> bool {
        have_root()
    }
    fn run_system(
        &self,
        _cfg: &HelperConfig,
        argv: &[String],
        timeout: Duration,
    ) -> CmdResult {
        SystemRunner.run_cmd(argv, timeout)
    }
    fn launchctl(
        &self,
        cfg: &HelperConfig,
        argv: &[String],
        timeout: Duration,
    ) -> CmdResult {
        let mut full = vec!["launchctl".to_string()];
        full.extend(argv.iter().cloned());
        self.run_system(cfg, &full, timeout)
    }
    fn probe(&self, cfg: &HelperConfig, timeout: Duration) -> ProbeResult {
        probe_with(&cfg.socket_path, timeout)
    }
    fn install_binary(&self, cfg: &HelperConfig) -> Result<InstallCopy, String> {
        default_install_binary(cfg)
    }
    fn rollback_binary(&self, cfg: &HelperConfig, copy: &InstallCopy) {
        let _ = fs::remove_dir_all(&cfg.install_dir);
        if let Some(old) = &copy.old {
            let _ = fs::rename(old, &cfg.install_dir);
        }
    }
    fn cleanup_old(&self, old: &Path) {
        let _ = fs::remove_dir_all(old);
    }
    fn smoke_test(
        &self,
        cfg: &HelperConfig,
        installed_bin: &Path,
        data: &Path,
    ) -> Result<String, String> {
        default_smoke_test(cfg, installed_bin, data)
    }
    fn sleep(&self, d: Duration) {
        thread::sleep(d);
    }
    fn platform(&self, cfg: &HelperConfig) -> String {
        cfg.platform()
    }
}

pub struct SystemOps;

impl HelperOps for SystemOps {}

fn chown_0_0(path: &Path) {
    if let Ok(c) = CString::new(path.to_string_lossy().as_bytes()) {
        unsafe {
            let _ = libc::chown(c.as_ptr(), 0, 0);
        }
    }
}

fn copy_file_mode(src: &Path, dst: &Path, mode: u32) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dst)?;
    let _ = fs::set_permissions(dst, fs::Permissions::from_mode(mode));
    chown_0_0(dst);
    Ok(())
}

/// 默认安装复制：`<bin_dir>/proxyctl`（以及可选的 `bin/sing-box`）复制到 `install_dir`，
/// 先写临时目录再整体替换，旧副本留给冒烟测试失败时回滚。
pub fn default_install_binary(cfg: &HelperConfig) -> Result<InstallCopy, String> {
    let src = cfg.bin_dir.join("proxyctl");
    if !src.is_file() {
        return Err(format!("缺少文件：{}", src.display()));
    }
    if let Some(parent) = cfg.install_dir.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o755));
        chown_0_0(parent);
    }
    let name = cfg
        .install_dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "proxyctl-helper".to_string());
    let tmp = cfg
        .install_dir
        .with_file_name(format!("{name}.tmp-{}", std::process::id()));
    if tmp.exists() {
        let _ = fs::remove_dir_all(&tmp);
    }
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700));
    let res: Result<(), String> = (|| {
        copy_file_mode(&src, &tmp.join("proxyctl"), 0o755).map_err(|e| e.to_string())?;
        let core_src = cfg.bin_dir.join("bin").join("sing-box");
        if core_src.is_file() {
            copy_file_mode(&core_src, &tmp.join("bin").join("sing-box"), 0o755)
                .map_err(|e| e.to_string())?;
            let _ = fs::set_permissions(tmp.join("bin"), fs::Permissions::from_mode(0o755));
            chown_0_0(&tmp.join("bin"));
        }
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
        chown_0_0(&tmp);
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let old = cfg
        .install_dir
        .with_file_name(format!("{name}.old-{}", std::process::id()));
    let mut had_old = cfg.install_dir.exists();
    if had_old {
        if fs::rename(&cfg.install_dir, &old).is_err() {
            let _ = fs::remove_dir_all(&cfg.install_dir);
            had_old = false;
        }
    }
    if let Err(e) = fs::rename(&tmp, &cfg.install_dir) {
        let _ = fs::remove_dir_all(&tmp);
        if had_old {
            let _ = fs::rename(&old, &cfg.install_dir);
        }
        return Err(e.to_string());
    }
    Ok(InstallCopy {
        bin: cfg.install_dir.join("proxyctl"),
        old: if had_old { Some(old) } else { None },
    })
}

/// 默认冒烟测试：用干净环境跑 `installed_bin --version`，确认副本能起来。
pub fn default_smoke_test(
    cfg: &HelperConfig,
    installed_bin: &Path,
    data: &Path,
) -> Result<String, String> {
    let env = vec![
        (
            "PATH".to_string(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_string(),
        ),
        ("HOME".to_string(), "/var/root".to_string()),
        (
            "PROXYCTL_HOME".to_string(),
            data.to_string_lossy().into_owned(),
        ),
        ("LANG".to_string(), "en_US.UTF-8".to_string()),
    ];
    let argv = vec![installed_bin.to_string_lossy().into_owned(), "--version".to_string()];
    let _ = cfg;
    let po = crate::platform::run_process(
        &argv,
        Duration::from_secs(30),
        Some(&env),
        None,
        true,
        Some(Duration::from_secs(3)),
    )
    .map_err(|e| format!("OSError: {e}"))?;
    if po.timed_out {
        return Err("TimeoutExpired: 30 秒超时".to_string());
    }
    let rc = po.rc.unwrap_or(-1);
    if rc != 0 {
        let combined = format!("{}{}", po.stdout, po.stderr);
        let trimmed: String = combined.trim().chars().take(400).collect();
        return Err(trimmed);
    }
    Ok(po.stdout.trim().to_string())
}

fn write_plist(cfg: &HelperConfig, text: &str) -> io::Result<()> {
    if let Some(parent) = cfg.plist_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&cfg.plist_path, text.as_bytes())?;
    let _ = fs::set_permissions(&cfg.plist_path, fs::Permissions::from_mode(0o644));
    chown_0_0(&cfg.plist_path);
    Ok(())
}

fn rollback_install(
    cfg: &HelperConfig,
    ops: &dyn HelperOps,
    prev_plist: Option<&[u8]>,
    prev_state: &Value,
    out: &mut CmdOutput,
) {
    let mut res: Result<(), String> = Ok(());
    match prev_plist {
        None => {
            let _ = fs::remove_file(&cfg.plist_path);
        }
        Some(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            if let Err(e) = write_plist(cfg, &text) {
                res = Err(e.to_string());
            }
        }
    }
    if res.is_ok() {
        if prev_state
            .as_object()
            .map(|o| !o.is_empty())
            .unwrap_or(false)
        {
            if let Err(e) = save_state(cfg, prev_state) {
                res = Err(e.to_string());
            }
        } else {
            let _ = fs::remove_file(&cfg.state_path);
        }
    }
    if res.is_ok() {
        let _ = ops.launchctl(
            cfg,
            &["bootout".to_string(), format!("system/{LABEL}")],
            Duration::from_secs(30),
        );
        if prev_plist.is_some() {
            let _ = ops.launchctl(
                cfg,
                &[
                    "bootstrap".to_string(),
                    "system".to_string(),
                    cfg.plist_path.to_string_lossy().into_owned(),
                ],
                Duration::from_secs(30),
            );
        }
        out.warn("已回滚到安装前的 plist / state");
    } else if let Err(e) = res {
        out.err(format!(
            "回滚失败：{e}（先别重启机器，手动检查 {}）",
            cfg.plist_path.display()
        ));
    }
}

fn need_root(action: &str, out: &mut CmdOutput) {
    out.err(format!("需要 root：sudo proxyctl helper {action}"));
    out.hint("（App 里从「设置 → 特权助手」安装时会用系统授权弹窗提权）");
}

/// 安装/升级特权助手（可注入 ops）。
pub fn install_with_ops(
    cfg: &HelperConfig,
    uid: Option<u32>,
    ops: &dyn HelperOps,
) -> CmdOutput {
    let mut out = CmdOutput::default();
    if !ops.is_root() {
        need_root("install", &mut out);
        out.code = 1;
        return out;
    }
    let who = installer_uid(uid);
    if who == 0 {
        out.hint("没能确认发起安装的用户（SUDO_UID 与 /dev/console 都不可用）");
        out.hint("白名单里只有 root，普通用户 GUI 仍会被拒绝；用 --uid N 显式指定");
    }
    if ops.platform(cfg) == "linux" {
        return install_linux(cfg, who, ops, out);
    }
    let data = data_root(cfg);
    let copy = match ops.install_binary(cfg) {
        Ok(c) => c,
        Err(e) => {
            out.err(format!("复制代码失败：{e}"));
            out.code = 1;
            return out;
        }
    };
    out.ok(format!(
        "代码副本：{}（root:wheel，仅 root 可写）",
        cfg.install_dir.display()
    ));
    if let Err(why) = ops.smoke_test(cfg, &copy.bin, &data) {
        ops.rollback_binary(cfg, &copy);
        out.err(format!("运行代码副本失败：{why}"));
        out.hint("请确认 proxyctl 二进制可在 root 环境下正常执行");
        out.code = 1;
        return out;
    }
    if let Some(old) = &copy.old {
        ops.cleanup_old(old);
    }
    let old_state = load_state(cfg);
    let prev_plist = fs::read(&cfg.plist_path).ok();
    let text = match service::render_helper_plist(&copy.bin, &data) {
        Ok(t) => t,
        Err(e) => {
            out.err(e);
            out.code = 1;
            return out;
        }
    };
    if let Err(e) = write_plist(cfg, &text) {
        out.err(format!("写 LaunchDaemon 失败：{e}"));
        out.hint(format!(
            "检查 {} 是否可写（需要 root）",
            cfg.plist_path
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        ));
        out.code = 1;
        return out;
    }
    out.ok(format!(
        "已写入 LaunchDaemon：{}",
        cfg.plist_path.display()
    ));
    let allowed = merge_uids(&old_state, Some(who));
    let state = json!({
        "version": VERSION,
        "root": data.to_string_lossy(),
        "code": cfg.install_dir.to_string_lossy(),
        "bin": copy.bin.to_string_lossy(),
        "allowed_uids": allowed,
        "installed_at": now_iso(),
    });
    if let Err(e) = save_state(cfg, &state) {
        out.err(format!("写状态文件失败：{e}"));
        out.code = 1;
        return out;
    }
    out.ok(format!(
        "已授权 uid：{}",
        allowed
            .iter()
            .map(|u| u.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let _ = ops.launchctl(
        cfg,
        &["bootout".to_string(), format!("system/{LABEL}")],
        Duration::from_secs(30),
    );
    // macOS launchd 的 bootout 是异步卸载：旧进程退出前立刻 bootstrap 常报 rc 5，
    // 遇到 5 时短退避重试。
    let mut rc = 0;
    let mut o = String::new();
    for delay in [0u64, 400, 800, 1500, 2000] {
        if delay > 0 {
            ops.sleep(Duration::from_millis(delay));
        }
        let res = ops.launchctl(
            cfg,
            &[
                "bootstrap".to_string(),
                "system".to_string(),
                cfg.plist_path.to_string_lossy().into_owned(),
            ],
            Duration::from_secs(30),
        );
        rc = res.rc;
        o = res.combined_trimmed();
        if rc == 0 || rc != 5 {
            break;
        }
    }
    if rc != 0 {
        out.err(format!("launchctl bootstrap 失败（{rc}）：{o}"));
        out.hint(format!("手动排查：launchctl print system/{LABEL}"));
        rollback_install(cfg, ops, prev_plist.as_deref(), &old_state, &mut out);
        out.code = 1;
        return out;
    }
    let res = ops.launchctl(
        cfg,
        &["enable".to_string(), format!("system/{LABEL}")],
        Duration::from_secs(30),
    );
    if res.rc != 0 {
        out.warn(format!(
            "launchctl enable 失败（{}）：{}（RunAtLoad 仍会拉起，可忽略）",
            res.rc,
            res.combined_trimmed()
        ));
    }
    let deadline = Instant::now() + cfg.install_wait;
    let mut why = "未探测".to_string();
    while Instant::now() < deadline {
        let pr = ops.probe(cfg, Duration::from_secs(1));
        why = pr.why.clone();
        if pr.running && pr.resp.as_ref().map(|r| r.is_ok()).unwrap_or(false) {
            out.ok(format!(
                "特权助手已就绪：{}",
                cfg.socket_path.display()
            ));
            out.info(format!("审计日志：{}", cfg.audit_log.display()));
            out.code = 0;
            return out;
        }
        ops.sleep(Duration::from_millis(200));
    }
    out.err(format!(
        "助手已安装但 {}s 内没有就绪（{why}）",
        cfg.install_wait.as_secs()
    ));
    out.hint(format!("看日志：tail -50 {}", cfg.audit_log.display()));
    out.hint(format!("或：launchctl print system/{LABEL}"));
    rollback_install(cfg, ops, prev_plist.as_deref(), &old_state, &mut out);
    out.code = 1;
    out
}

fn install_linux(
    cfg: &HelperConfig,
    who: u32,
    ops: &dyn HelperOps,
    mut out: CmdOutput,
) -> CmdOutput {
    let data = data_root(cfg);
    let copy = match ops.install_binary(cfg) {
        Ok(c) => c,
        Err(e) => {
            out.err(format!("复制代码失败：{e}"));
            out.code = 1;
            return out;
        }
    };
    out.ok(format!(
        "代码副本：{}（root:wheel，仅 root 可写）",
        cfg.install_dir.display()
    ));
    if let Err(why) = ops.smoke_test(cfg, &copy.bin, &data) {
        ops.rollback_binary(cfg, &copy);
        out.err(format!("运行代码副本失败：{why}"));
        out.code = 1;
        return out;
    }
    if let Some(old) = &copy.old {
        ops.cleanup_old(old);
    }
    let unit_path = PathBuf::from("/etc/systemd/system").join(service::SYSTEMD_HELPER_UNIT);
    let old_state = load_state(cfg);
    let prev_unit = fs::read(&unit_path).ok();
    if let Err(e) = service::write_systemd_unit(
        &unit_path,
        &service::render_systemd_helper_unit(&copy.bin, &data),
    ) {
        out.err(format!("写 systemd unit 失败：{e}"));
        out.code = 1;
        return out;
    }
    out.ok(format!("已写入 systemd unit：{}", unit_path.display()));
    let allowed = merge_uids(&old_state, Some(who));
    let state = json!({
        "version": VERSION,
        "root": data.to_string_lossy(),
        "code": cfg.install_dir.to_string_lossy(),
        "bin": copy.bin.to_string_lossy(),
        "allowed_uids": allowed,
        "installed_at": now_iso(),
    });
    if let Err(e) = save_state(cfg, &state) {
        out.err(format!("写状态文件失败：{e}"));
        out.code = 1;
        return out;
    }
    out.ok(format!(
        "已授权 uid：{}",
        allowed
            .iter()
            .map(|u| u.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let _ = ops.run_system(
        cfg,
        &[
            "systemctl".to_string(),
            "daemon-reload".to_string(),
        ],
        Duration::from_secs(15),
    );
    let res = ops.run_system(
        cfg,
        &[
            "systemctl".to_string(),
            "enable".to_string(),
            "--now".to_string(),
            service::SYSTEMD_HELPER_UNIT.to_string(),
        ],
        Duration::from_secs(30),
    );
    if res.rc != 0 {
        out.err(format!(
            "systemctl enable 失败（{}）：{}",
            res.rc,
            res.combined_trimmed()
        ));
        rollback_linux(cfg, ops, prev_unit.as_deref(), &old_state, &unit_path, &mut out);
        out.code = 1;
        return out;
    }
    let deadline = Instant::now() + cfg.install_wait;
    let mut why = "未探测".to_string();
    while Instant::now() < deadline {
        let pr = ops.probe(cfg, Duration::from_secs(1));
        why = pr.why.clone();
        if pr.running && pr.resp.as_ref().map(|r| r.is_ok()).unwrap_or(false) {
            out.ok(format!(
                "特权助手已就绪：{}",
                cfg.socket_path.display()
            ));
            out.info(format!("审计日志：{}", cfg.audit_log.display()));
            out.code = 0;
            return out;
        }
        ops.sleep(Duration::from_millis(200));
    }
    out.err(format!(
        "助手已安装但 {}s 内没有就绪（{why}）",
        cfg.install_wait.as_secs()
    ));
    out.hint(format!("看日志：tail -50 {}", cfg.audit_log.display()));
    rollback_linux(cfg, ops, prev_unit.as_deref(), &old_state, &unit_path, &mut out);
    out.code = 1;
    out
}

fn rollback_linux(
    cfg: &HelperConfig,
    ops: &dyn HelperOps,
    prev_unit: Option<&[u8]>,
    prev_state: &Value,
    unit_path: &Path,
    out: &mut CmdOutput,
) {
    match prev_unit {
        None => {
            let _ = fs::remove_file(unit_path);
        }
        Some(bytes) => {
            let _ = service::write_systemd_unit(unit_path, &String::from_utf8_lossy(bytes));
        }
    }
    if prev_state
        .as_object()
        .map(|o| !o.is_empty())
        .unwrap_or(false)
    {
        let _ = save_state(cfg, prev_state);
    } else {
        let _ = fs::remove_file(&cfg.state_path);
    }
    let _ = ops.run_system(
        cfg,
        &[
            "systemctl".to_string(),
            "daemon-reload".to_string(),
        ],
        Duration::from_secs(15),
    );
    out.warn("已回滚到安装前的 unit / state");
}

/// 卸载特权助手（可注入 ops）。
pub fn uninstall_with_ops(cfg: &HelperConfig, ops: &dyn HelperOps) -> CmdOutput {
    let mut out = CmdOutput::default();
    if !ops.is_root() {
        need_root("uninstall", &mut out);
        out.code = 1;
        return out;
    }
    if ops.platform(cfg) == "linux" {
        return uninstall_linux(cfg, ops, out);
    }
    let res = ops.launchctl(
        cfg,
        &["bootout".to_string(), format!("system/{LABEL}")],
        Duration::from_secs(30),
    );
    let (rc, o) = (res.rc, res.combined_trimmed());
    let pr = ops.probe(cfg, Duration::from_secs(1));
    // bootout 失败且助手还活着：什么都不删，否则白名单与 state 没了但进程还在跑。
    if rc != 0 && pr.running {
        out.err(format!("launchctl bootout 失败（{rc}）：{o}"));
        out.hint(format!("助手仍在运行（{}），未删除任何文件", pr.why));
        out.hint(format!("手动停止：sudo launchctl bootout system/{LABEL}"));
        out.code = 1;
        return out;
    }
    let mut removed: Vec<String> = Vec::new();
    let mut failed = 0usize;
    for p in [&cfg.plist_path, &cfg.socket_path] {
        match fs::remove_file(p) {
            Ok(()) => removed.push(p.to_string_lossy().into_owned()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                out.err(format!("删除 {} 失败：{e}", p.display()));
                failed += 1;
            }
        }
    }
    match fs::remove_file(&cfg.state_path) {
        Ok(()) => removed.push(cfg.state_path.to_string_lossy().into_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            out.err(format!("删除 {} 失败：{e}", cfg.state_path.display()));
            failed += 1;
        }
    }
    if let Some(parent) = cfg.state_path.parent() {
        let _ = fs::remove_dir(parent);
    }
    match fs::remove_dir_all(&cfg.install_dir) {
        Ok(()) => removed.push(cfg.install_dir.to_string_lossy().into_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            out.err(format!("删除代码副本失败：{e}"));
            failed += 1;
        }
    }
    if !removed.is_empty() {
        out.ok(format!("已卸载特权助手：{}", removed.join("、")));
    } else {
        out.info("没有安装痕迹，无需卸载");
    }
    out.info(format!("审计日志保留：{}", cfg.audit_log.display()));
    out.code = if failed > 0 { 1 } else { 0 };
    out
}

fn uninstall_linux(cfg: &HelperConfig, ops: &dyn HelperOps, mut out: CmdOutput) -> CmdOutput {
    let unit_path = PathBuf::from("/etc/systemd/system").join(service::SYSTEMD_HELPER_UNIT);
    let res = ops.run_system(
        cfg,
        &[
            "systemctl".to_string(),
            "disable".to_string(),
            "--now".to_string(),
            service::SYSTEMD_HELPER_UNIT.to_string(),
        ],
        Duration::from_secs(30),
    );
    let pr = ops.probe(cfg, Duration::from_secs(1));
    if res.rc != 0 && pr.running {
        out.err(format!(
            "systemctl disable 失败（{}）：{}",
            res.rc,
            res.combined_trimmed()
        ));
        out.hint(format!("助手仍在运行（{}），未删除任何文件", pr.why));
        out.code = 1;
        return out;
    }
    let mut removed: Vec<String> = Vec::new();
    let mut failed = 0usize;
    for p in [&unit_path, &cfg.socket_path, &cfg.state_path] {
        match fs::remove_file(p) {
            Ok(()) => removed.push(p.to_string_lossy().into_owned()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                out.err(format!("删除 {} 失败：{e}", p.display()));
                failed += 1;
            }
        }
    }
    if let Some(parent) = cfg.state_path.parent() {
        let _ = fs::remove_dir(parent);
    }
    match fs::remove_dir_all(&cfg.install_dir) {
        Ok(()) => removed.push(cfg.install_dir.to_string_lossy().into_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            out.err(format!("删除代码副本失败：{e}"));
            failed += 1;
        }
    }
    let _ = ops.run_system(
        cfg,
        &[
            "systemctl".to_string(),
            "daemon-reload".to_string(),
        ],
        Duration::from_secs(15),
    );
    if !removed.is_empty() {
        out.ok(format!("已卸载特权助手：{}", removed.join("、")));
    } else {
        out.info("没有安装痕迹，无需卸载");
    }
    out.info(format!("审计日志保留：{}", cfg.audit_log.display()));
    out.code = if failed > 0 { 1 } else { 0 };
    out
}

/// 查看状态（可注入 ops）。`--json` 只输出一行 JSON，绝不混提示文本。
pub fn status_with_ops(
    cfg: &HelperConfig,
    as_json: bool,
    ops: &dyn HelperOps,
) -> CmdOutput {
    let mut out = CmdOutput::default();
    let state = load_state(cfg);
    let installed = cfg.plist_path.exists();
    let pr = ops.probe(cfg, cfg.ping_timeout);
    let running = pr.running;
    let mut version: Option<String> = state
        .get("version")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    if version.is_none() && running {
        if let Some(r) = &pr.resp {
            if let Some(v) = r.version() {
                if !v.is_empty() {
                    version = Some(v.to_string());
                }
            }
        }
    }
    let mut error: Option<String> = None;
    if !installed {
        error = Some("特权助手未安装（sudo proxyctl helper install）".to_string());
    } else if !running {
        error = Some(format!("已安装但不可用：{}", pr.why));
    } else if pr.why == "forbidden" {
        error = Some("当前用户不在助手白名单，重新安装助手可授权".to_string());
    }
    let data = json!({
        "ok": true,
        "installed": installed,
        "running": running,
        "version": version,
        "socket": cfg.socket_path.to_string_lossy(),
        "error": error,
    });
    if as_json {
        out.stdout = serde_json::to_string(&data).unwrap_or_default();
        out.stdout.push('\n');
        out.code = 0;
        return out;
    }
    if installed && running && error.is_none() {
        out.ok(format!(
            "特权助手已安装并运行（{}）",
            version.as_deref().unwrap_or("?")
        ));
        out.info(format!(
            "socket：{}（0660 root:staff，uid 白名单）",
            cfg.socket_path.display()
        ));
        out.info(format!("审计日志：{}", cfg.audit_log.display()));
    } else if installed && running {
        out.warn("特权助手在运行，但当前用户没有被授权");
        out.info(error.unwrap_or_default());
        out.info("重新授权：sudo proxyctl helper install");
    } else if installed {
        out.warn("特权助手已安装，但没有在运行");
        out.info(error.unwrap_or_default());
        out.info(format!(
            "重启任务：sudo launchctl kickstart -k system/{LABEL}"
        ));
    } else {
        out.warn("特权助手未安装（TUN/DNS 等特权操作需要它）");
        out.info("安装：sudo proxyctl helper install");
    }
    out.code = 0;
    out
}

/// 前台运行 socket 服务（可注入 ops）。
pub fn serve_with_ops(
    cfg: &HelperConfig,
    root_only: bool,
    ops: &dyn HelperOps,
) -> CmdOutput {
    let mut out = CmdOutput::default();
    if root_only && !ops.is_root() {
        out.err("serve 必须以 root 运行（launchd LaunchDaemon 会这么做）");
        out.code = 1;
        return out;
    }
    let mut server = match HelperServer::bind(cfg.clone()) {
        Ok(s) => s,
        Err(e) => {
            out.err(e.to_string());
            out.code = 1;
            return out;
        }
    };
    SIGNAL_STOP.store(false, Ordering::SeqCst);
    install_signal_handlers();
    server.serve_forever();
    out.code = 0;
    out
}

// --------------------------------------------------------------------------- 公共入口

/// 安装/升级特权助手（真实系统）。
pub fn install(cfg: &HelperConfig, uid: Option<u32>) -> i32 {
    let res = install_with_ops(cfg, uid, &SystemOps);
    res.flush();
    res.code
}

/// 卸载特权助手（真实系统）。
pub fn uninstall(cfg: &HelperConfig) -> i32 {
    let res = uninstall_with_ops(cfg, &SystemOps);
    res.flush();
    res.code
}

/// 查看状态（真实系统）。
pub fn status(cfg: &HelperConfig, as_json: bool) -> i32 {
    let res = status_with_ops(cfg, as_json, &SystemOps);
    res.flush();
    res.code
}

/// 前台跑 socket 服务（真实系统）。正常运行时一行都不打印。
pub fn serve(cfg: &HelperConfig, root_only: bool) -> i32 {
    let res = serve_with_ops(cfg, root_only, &SystemOps);
    res.flush();
    res.code
}

// --------------------------------------------------------------------------- CLI

pub fn usage() -> String {
    format!(
        "proxyctl helper — proxyctl 特权助手（root LaunchDaemon）\n\
\n\
用法: proxyctl helper <action> [选项]\n\
\n\
动作:\n\
  install [--uid N] [--python P]   安装/升级特权助手（需要 root）\n\
  uninstall                        卸载特权助手（需要 root）\n\
  status [--json]                  查看安装与运行状态（不需要 root）\n\
  serve [--root]                   前台运行 socket 服务（launchd 内部）\n\
\n\
选项:\n\
  -V, --version                    显示版本\n\
  -h, --help                       显示帮助\n\
\n\
版本: helperd {VERSION}"
    )
}

fn parse_u32(s: &str) -> Option<u32> {
    s.trim().parse::<u32>().ok()
}

/// 助手 CLI 入口：参数与 Python 版 `helperd.py` 对齐（`argv` 不含程序名）。
pub fn main(argv: &[String]) -> i32 {
    let args: Vec<String> = argv.to_vec();
    if args.is_empty() {
        return status(&HelperConfig::default(), false);
    }
    let first = args[0].as_str();
    if first == "-h" || first == "--help" {
        println!("{}", usage());
        return 0;
    }
    if first == "-V" || first == "--version" {
        println!("helperd {VERSION}");
        return 0;
    }
    let action = first;
    let rest = &args[1..];
    match action {
        "install" => {
            let mut uid: Option<u32> = None;
            let mut i = 0usize;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-h" | "--help" => {
                        println!("{}", usage());
                        return 0;
                    }
                    "--uid" => {
                        i += 1;
                        match rest.get(i).and_then(|s| parse_u32(s)) {
                            Some(u) => uid = Some(u),
                            None => {
                                eprintln!("用法错误：--uid 需要一个非负整数");
                                return 2;
                            }
                        }
                    }
                    "--python" => {
                        // 兼容旧调用方：原生版本不再使用 Python，接受并忽略。
                        i += 1;
                        if rest.get(i).is_none() {
                            eprintln!("用法错误：--python 需要一个路径");
                            return 2;
                        }
                    }
                    other => {
                        if let Some(v) = other.strip_prefix("--uid=") {
                            match parse_u32(v) {
                                Some(u) => uid = Some(u),
                                None => {
                                    eprintln!("用法错误：--uid 需要一个非负整数");
                                    return 2;
                                }
                            }
                        } else if other.starts_with("--python=") {
                            // 兼容旧调用方，忽略。
                        } else {
                            eprintln!("用法错误：未知参数 {other}");
                            return 2;
                        }
                    }
                }
                i += 1;
            }
            install(&HelperConfig::default(), uid)
        }
        "uninstall" => {
            if let Some(a) = rest.first() {
                match a.as_str() {
                    "-h" | "--help" => {
                        println!("{}", usage());
                        return 0;
                    }
                    other => {
                        eprintln!("用法错误：未知参数 {other}");
                        return 2;
                    }
                }
            }
            uninstall(&HelperConfig::default())
        }
        "status" => {
            let mut as_json = false;
            for a in rest {
                match a.as_str() {
                    "-h" | "--help" => {
                        println!("{}", usage());
                        return 0;
                    }
                    "--json" => as_json = true,
                    other => {
                        eprintln!("用法错误：未知参数 {other}");
                        return 2;
                    }
                }
            }
            status(&HelperConfig::default(), as_json)
        }
        "serve" => {
            let mut root_only = false;
            for a in rest {
                match a.as_str() {
                    "-h" | "--help" => {
                        println!("{}", usage());
                        return 0;
                    }
                    "--root" => root_only = true,
                    other => {
                        eprintln!("用法错误：未知参数 {other}");
                        return 2;
                    }
                }
            }
            serve(&HelperConfig::default(), root_only)
        }
        other => {
            eprintln!("✘ 未知动作：{other}");
            2
        }
    }
}

/// 从进程环境读取参数并运行 CLI。
pub fn main_default() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    main(&args)
}

// --------------------------------------------------------------------------- 辅助函数（供测试/外部）

/// 当前用户 uid/gid（便捷包装）。
pub fn current_peer() -> (u32, u32) {
    (current_uid(), current_gid())
}
