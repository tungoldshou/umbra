//! stdout/stderr 输出辅助：对齐 Python 版 out/ok/warn/info/err/die 与颜色语义。

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const C_OK: &str = "\x1b[32m";
pub const C_WARN: &str = "\x1b[33m";
pub const C_ERR: &str = "\x1b[31m";
pub const C_DIM: &str = "\x1b[2m";
pub const C_R: &str = "\x1b[0m";

static QUIET: AtomicUsize = AtomicUsize::new(0);

pub fn color_enabled() -> bool {
    unsafe { libc::isatty(libc::STDOUT_FILENO) == 1 }
}

/// 取颜色码（非 tty 时返回空串，对齐 Python 模块加载时的判断）。
pub fn c(code: &'static str) -> &'static str {
    if color_enabled() {
        code
    } else {
        ""
    }
}

pub fn is_quiet() -> bool {
    QUIET.load(Ordering::SeqCst) > 0
}

/// 临时静默人类输出（RAII，异常安全）。
pub struct QuietGuard {
    prev: usize,
}

impl QuietGuard {
    pub fn enter() -> Self {
        let prev = QUIET.fetch_add(1, Ordering::SeqCst);
        Self { prev }
    }
}

impl Drop for QuietGuard {
    fn drop(&mut self) {
        QUIET.store(self.prev, Ordering::SeqCst);
    }
}

pub fn out(msg: &str) {
    if is_quiet() {
        return;
    }
    println!("{msg}");
}

pub fn ok(msg: &str) {
    out(&format!("{}✔{} {msg}", c(C_OK), c(C_R)));
}

pub fn warn(msg: &str) {
    out(&format!("{}!{} {msg}", c(C_WARN), c(C_R)));
}

pub fn info(msg: &str) {
    out(&format!("{}·{} {msg}", c(C_DIM), c(C_R)));
}

pub fn err_msg(msg: &str) {
    if is_quiet() {
        eprintln!("{msg}");
        return;
    }
    println!("{}✘{} {msg}", c(C_ERR), c(C_R));
}

pub fn die(msg: &str) -> ! {
    err_msg(msg);
    std::process::exit(1);
}

pub fn die_code(msg: &str, code: i32) -> ! {
    err_msg(msg);
    std::process::exit(code);
}

/// fd 1 重定向守卫：构造时 dup(1) 保存并 dup2(/dev/null, 1)，Drop 时恢复。
struct StdoutSilence {
    saved: libc::c_int,
    devnull: libc::c_int,
}

impl StdoutSilence {
    fn enter() -> Option<Self> {
        unsafe {
            let _ = libc::fflush(std::ptr::null_mut());
            let saved = libc::dup(libc::STDOUT_FILENO);
            if saved < 0 {
                return None;
            }
            let devnull = libc::open(
                b"/dev/null\0".as_ptr() as *const libc::c_char,
                libc::O_WRONLY,
            );
            if devnull < 0 {
                libc::close(saved);
                return None;
            }
            if libc::dup2(devnull, libc::STDOUT_FILENO) < 0 {
                libc::close(saved);
                libc::close(devnull);
                return None;
            }
            Some(Self { saved, devnull })
        }
    }
}

impl Drop for StdoutSilence {
    fn drop(&mut self) {
        let _ = std::io::stdout().flush();
        unsafe {
            let _ = libc::fflush(std::ptr::null_mut());
            let _ = libc::dup2(self.saved, libc::STDOUT_FILENO);
            libc::close(self.saved);
            libc::close(self.devnull);
        }
    }
}

/// 把库函数内部无条件 `println!` 临时重定向到 /dev/null（--json 时不污染 stdout）。
pub fn with_stdout_silenced<T>(silence: bool, f: impl FnOnce() -> T) -> T {
    if !silence {
        return f();
    }
    let _guard = StdoutSilence::enter();
    f()
}
