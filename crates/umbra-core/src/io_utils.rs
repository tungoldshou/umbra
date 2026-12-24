use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub fn sha256_text(text: &str) -> String {
    sha256_bytes(text.as_bytes())
}

/// 若在 sudo 下运行，返回 (uid, gid) 以便把新建文件所有权交还给原始调用用户。
pub fn invoking_user() -> Option<(u32, u32)> {
    let uid: u32 = std::env::var("SUDO_UID").ok()?.parse().ok()?;
    let gid: u32 = std::env::var("SUDO_GID").ok()?.parse().ok()?;
    Some((uid, gid))
}

/// 如果当前是 root 且处于 sudo 下，将路径所有权归还给调用者。
pub fn handback(path: &Path) {
    #[cfg(unix)]
    unsafe {
        if libc::geteuid() != 0 {
            return;
        }
        if let Some((uid, gid)) = invoking_user() {
            if let Ok(cpath) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) {
                let _ = libc::lchown(cpath.as_ptr(), uid, gid);
            }
        }
    }
}

/// 检查路径不能是符号链接（防止 root 写入时被符号链接攻击）。
pub fn ensure_no_symlink(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            bail!("拒绝写入符号链接：{}", path.display());
        }
    }
    Ok(())
}

/// 检查路径本身与直接父目录都不是符号链接（对齐 Python `_no_symlink`）。
pub fn ensure_no_symlink_checked(path: &Path, what: &str) -> Result<()> {
    for cand in [Some(path), path.parent()].into_iter().flatten() {
        match fs::symlink_metadata(cand) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!("拒绝写入符号链接{what}：{}", cand.display());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => bail!("{what}不可访问：{}（{e}）", cand.display()),
        }
    }
    Ok(())
}

/// 原子写入文件（临时文件 + chmod + rename），并归还所有权。
pub fn atomic_write(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    ensure_no_symlink(path)?;
    if let Some(parent) = path.parent() {
        ensure_no_symlink_checked(parent, "目录")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("创建目录失败：{}", parent.display()))?;
    }
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        pid,
        nanos
    ));
    ensure_no_symlink(&tmp)?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .with_context(|| format!("创建临时文件失败：{}", tmp.display()))?;
    f.write_all(content)?;
    f.sync_all().ok();
    drop(f);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)).ok();
    fs::rename(&tmp, path)
        .with_context(|| format!("原子替换文件失败：{}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).ok();
    handback(path);
    Ok(())
}

/// 运行外部命令并收集 stdout+stderr；返回 (rc, output)。
/// 找不到命令返回 127，超时 kill 后返回 124（对齐 Python `sh`）。
pub fn run_cmd(cmd: &[String], timeout_secs: u64) -> (i32, String) {
    if cmd.is_empty() {
        return (127, String::new());
    }
    let mut child = match Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let rc = if e.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                1
            };
            return (rc, e.to_string());
        }
    };
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stdout {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stderr {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= Duration::from_secs(timeout_secs) {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break None,
        }
    };
    let mut combined = out_thread.join().unwrap_or_default();
    combined.extend_from_slice(&err_thread.join().unwrap_or_default());
    let text = String::from_utf8_lossy(&combined).to_string();
    match status {
        Some(st) => (st.code().unwrap_or(-1), text),
        None => (124, text),
    }
}

/// 0600 安全写（用于 nodes.json / config.json / api_secret / 规则集）。
pub fn secure_write(path: &Path, content: &[u8]) -> Result<()> {
    atomic_write(path, content, 0o600)
}

/// 基于 flock 的文件排他锁。
pub struct FileLock {
    _file: File,
}

impl FileLock {
    pub fn acquire_nonblocking(path: &Path) -> Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            handback(path);
            Ok(Some(Self { _file: file }))
        } else {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                Ok(None)
            } else {
                Err(err.into())
            }
        }
    }

    pub fn acquire_blocking(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        handback(path);
        Ok(Self { _file: file })
    }
}
