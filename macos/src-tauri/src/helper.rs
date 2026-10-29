//! 特权助手客户端（helperd.py）。
//!
//! 为什么需要助手：TUN、系统代理、系统 DNS、重启内核都要 root，但客户端**不能**常驻 root
//! （GUI 以 root 跑会把 runtime/ 里的文件全变成 root 属主，反而读不到 api_secret）。
//! 所以装一个 LaunchDaemon 常驻 root，GUI 通过 unix socket 发白名单命令，一次授权长期免密。
//!
//! 协议（与 helper-dev 锁定，见 task-2）：
//! ```text
//! 请求 一行 {"v":1,"cmd":"up","args":["--tun"]}\n
//! 成功 {"ok":true,"code":0,"out":"...","err":"...","ms":12}
//! 失败 {"ok":false,"error":"中文原因","code":"forbidden"}
//! ```
//! 注意 **成功时 code 是数字、失败时是字符串** —— 用 serde_json::Value 接最省事。

use crate::dto::PrivResult;
use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SOCKET_PATH: &str = "/var/run/proxyctl-helper.sock";
pub const STATE_PATH: &str = "/var/db/proxyctl/helper.json";
pub const PLIST_PATH: &str = "/Library/LaunchDaemons/com.zc.proxyctl.helper.plist";
#[allow(dead_code)] // 审计日志路径：客户端不读，但要在代码里留档（排障时用）
pub const AUDIT_LOG: &str = "/var/log/proxyctl-helper.log";

/// 助手只接受这些命令（与 helperd.py 的白名单一致）。客户端先自己挡一遍，
/// 免得发出必然被拒的请求。
pub const ALLOWED: &[&str] = &["ping", "up", "down", "restart", "dns", "repair", "doctor"];

/// 单条请求上限 8KB，超过助手直接回 too_large。
pub const MAX_REQUEST_BYTES: usize = 8 * 1024;

/// 执行类命令最长 180s（helperd 侧的超时），客户端多留 20s 余量。
pub const EXEC_TIMEOUT: Duration = Duration::from_secs(200);
/// ping 很快，2s 没回就是没在跑。
pub const PING_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HelperRequest {
    pub v: u8,
    pub cmd: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[allow(dead_code)] // ms 是助手侧耗时，目前只用于日志排查
pub struct HelperResponse {
    #[serde(default)]
    pub ok: bool,
    /// 成功是数字（proxyctl 退出码），失败是字符串短标识。
    #[serde(default)]
    pub code: Option<Value>,
    #[serde(default)]
    pub out: Option<String>,
    #[serde(default)]
    pub err: Option<String>,
    #[serde(default)]
    pub ms: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

impl HelperResponse {
    pub fn code_int(&self) -> i64 {
        self.code
            .as_ref()
            .and_then(|c| c.as_i64())
            .unwrap_or(if self.ok { 0 } else { -1 })
    }

    pub fn code_str(&self) -> Option<String> {
        self.code
            .as_ref()
            .and_then(|c| c.as_str())
            .map(str::to_string)
    }

    pub fn to_priv_result(&self) -> PrivResult {
        PrivResult {
            ok: self.ok,
            code: self.code_int(),
            out: self.out.clone().unwrap_or_default(),
            err: if self.ok {
                self.err.clone().unwrap_or_default()
            } else {
                // 失败时把中文原因放进 err，前端 toast 直接显示。
                self.error
                    .clone()
                    .or_else(|| self.err.clone())
                    .unwrap_or_else(|| "助手返回失败但没有原因".into())
            },
        }
    }
}

/// 编码一条请求（单行 JSON + 换行）。非法命令/超长直接拒，不发出去。
pub fn encode_request(cmd: &str, args: &[String]) -> AppResult<String> {
    if !ALLOWED.contains(&cmd) {
        return Err(AppError::invalid_arg(format!("助手不支持的命令：{cmd}")));
    }
    let req = HelperRequest {
        v: 1,
        cmd: cmd.to_string(),
        args: args.to_vec(),
    };
    let mut line = serde_json::to_string(&req)?;
    if line.len() > MAX_REQUEST_BYTES {
        return Err(AppError::invalid_arg("请求太大（上限 8KB）"));
    }
    line.push('\n');
    Ok(line)
}

pub fn parse_response(line: &str) -> AppResult<HelperResponse> {
    serde_json::from_str::<HelperResponse>(line.trim()).map_err(|e| {
        AppError::new("helper_protocol", format!("助手返回了看不懂的内容：{e}"))
            .hint("助手版本可能和客户端不匹配，重新安装助手试试")
    })
}

/// 助手是否装过（socket / plist / state 任一存在即算装过）。
/// 注意：装过 ≠ 在跑，running 只能靠 ping 判断。
pub fn installed() -> bool {
    Path::new(SOCKET_PATH).exists()
        || Path::new(PLIST_PATH).exists()
        || Path::new(STATE_PATH).exists()
}

/// 发一条命令给助手。socket 不在 → 立刻返回 helper_missing（不去 connect，省 1s）。
pub async fn call(
    socket: &Path,
    cmd: &str,
    args: &[String],
    timeout: Duration,
) -> AppResult<HelperResponse> {
    if !socket.exists() {
        return Err(AppError::helper_missing());
    }
    let line = encode_request(cmd, args)?;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let fut = async {
        let mut stream = tokio::net::UnixStream::connect(socket).await.map_err(|e| {
            AppError::new("helper_unreachable", format!("连不上助手 socket：{e}"))
                .hint("助手可能没在跑，重新安装或重启助手")
        })?;
        stream
            .write_all(line.as_bytes())
            .await
            .map_err(|e| AppError::new("helper_unreachable", format!("写助手 socket 失败：{e}")))?;
        stream.flush().await.ok();
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream.read(&mut chunk).await.map_err(|e| {
                AppError::new("helper_unreachable", format!("读助手 socket 失败：{e}"))
            })?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.contains(&b'\n') {
                break;
            }
            if buf.len() > 4 * 1024 * 1024 {
                return Err(AppError::new("helper_protocol", "助手响应过大"));
            }
        }
        let text = String::from_utf8_lossy(&buf).to_string();
        let first = text.lines().next().unwrap_or("").to_string();
        if first.trim().is_empty() {
            return Err(AppError::new("helper_protocol", "助手没有返回内容"));
        }
        parse_response(&first)
    };

    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => Err(AppError::timeout("特权助手", timeout.as_secs())),
    }
}

/// ping：拿 running + version。任何失败都返回 `(false, None, 原因)`，不抛错
/// —— 设置页要能一直显示「未运行」，而不是弹错误。
pub async fn ping(socket: &Path) -> (bool, Option<String>, Option<String>) {
    match call(socket, "ping", &[], PING_TIMEOUT).await {
        Ok(resp) if resp.ok => (true, resp.version.clone(), None),
        Ok(resp) => (
            false,
            None,
            Some(resp.error.unwrap_or_else(|| "助手拒绝了 ping".into())),
        ),
        Err(e) => (false, None, Some(e.message)),
    }
}

// ---------------------------------------------------------------- 提权（osascript）

/// POSIX 单引号转义：把 `'` 变成 `'\''`。用来拼给 `do shell script` 的命令行。
pub fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// 把命令行转成 AppleScript 字符串字面量（转义 `\` 和 `"`）。
fn applescript_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 生成 `do shell script "..." with administrator privileges` 的完整 AppleScript。
/// 走系统授权弹窗（Touch ID / 密码），一次输入后由 LaunchDaemon 常驻免密。
pub fn admin_script(command_line: &str) -> String {
    format!(
        "do shell script {} with administrator privileges",
        applescript_string(command_line)
    )
}

/// 安装/卸载命令：`<python> <root>/proxyctl helper install|uninstall`。
pub fn install_command_line(python: &Path, root: &Path, uninstall: bool) -> String {
    let action = if uninstall { "uninstall" } else { "install" };
    format!(
        "{} {} helper {}",
        shell_quote(&python.display().to_string()),
        shell_quote(&root.join("proxyctl").display().to_string()),
        action
    )
}

/// 跑提权命令。用户点「取消」时 osascript 退出码 1、stderr 含 "User canceled"，
/// 这里映射成 code=-128（跟 macOS 的 userCanceledErr 对齐），前端可以不当成错误弹。
pub async fn run_admin(command_line: &str, timeout: Duration) -> AppResult<PrivResult> {
    let script = admin_script(command_line);
    let mut cmd = tokio::process::Command::new("/usr/bin/osascript");
    cmd.arg("-e")
        .arg(&script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return Err(AppError::io("启动 osascript 失败", e));
        }
        Err(_) => return Err(AppError::timeout("提权操作", timeout.as_secs())),
    };
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let code = out.status.code().unwrap_or(-1);
    let cancelled = stderr.contains("User canceled") || stderr.contains("(-128)");
    Ok(PrivResult {
        ok: out.status.success(),
        code: if cancelled { -128 } else { code as i64 },
        out: stdout,
        err: if cancelled {
            "已取消（未授权）".to_string()
        } else {
            stderr
        },
    })
}

/// 助手 socket 路径（测试里可以指到临时文件）。
pub fn socket_path() -> PathBuf {
    PathBuf::from(SOCKET_PATH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_encodes_single_line_json() {
        let line = encode_request("up", &["--tun".to_string()]).unwrap();
        assert!(line.ends_with('\n'));
        assert_eq!(line.lines().count(), 1);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["cmd"], "up");
        assert_eq!(v["args"][0], "--tun");
    }

    #[test]
    fn request_rejects_unknown_command() {
        let err = encode_request("rm -rf /", &[]).unwrap_err();
        assert_eq!(err.code, "invalid_arg");
    }

    #[test]
    fn request_rejects_oversized_payload() {
        let big = "x".repeat(MAX_REQUEST_BYTES + 10);
        let err = encode_request("dns", &[big]).unwrap_err();
        assert_eq!(err.code, "invalid_arg");
    }

    #[test]
    fn response_parses_success_with_numeric_code() {
        let r = parse_response(r#"{"ok":true,"code":0,"out":"done","err":"","ms":12}"#).unwrap();
        assert!(r.ok);
        assert_eq!(r.code_int(), 0);
        let p = r.to_priv_result();
        assert!(p.ok);
        assert_eq!(p.out, "done");
        assert_eq!(p.code, 0);
    }

    #[test]
    fn response_parses_failure_with_string_code() {
        let r = parse_response(r#"{"ok":false,"error":"当前用户不在白名单","code":"forbidden"}"#)
            .unwrap();
        assert!(!r.ok);
        assert_eq!(r.code_str().as_deref(), Some("forbidden"));
        let p = r.to_priv_result();
        assert!(!p.ok);
        assert_eq!(p.err, "当前用户不在白名单");
    }

    #[test]
    fn ping_version_field_is_kept() {
        let r =
            parse_response(r#"{"ok":true,"code":0,"out":"","err":"","ms":1,"version":"0.3.2"}"#)
                .unwrap();
        assert_eq!(r.version.as_deref(), Some("0.3.2"));
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("/a/b c"), "'/a/b c'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn admin_script_escapes_quotes_and_backslashes() {
        let s = admin_script(r#"echo "hi" \ ok"#);
        assert!(s.starts_with("do shell script \""));
        assert!(s.ends_with("with administrator privileges"));
        assert!(s.contains(r#"\"hi\""#), "引号要转义: {s}");
        assert!(s.contains("\\\\"), "反斜杠要转义: {s}");
    }

    #[test]
    fn install_command_line_quotes_paths() {
        let line = install_command_line(
            Path::new("/opt/homebrew/bin/python3"),
            Path::new("/Users/zc/My Projects/proxyctl"),
            false,
        );
        assert_eq!(
            line,
            "'/opt/homebrew/bin/python3' '/Users/zc/My Projects/proxyctl/proxyctl' helper install"
        );
        assert!(
            install_command_line(Path::new("/usr/bin/python3"), Path::new("/r"), true)
                .ends_with("helper uninstall")
        );
    }

    #[test]
    fn call_without_socket_returns_helper_missing() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(call(
                Path::new("/tmp/pc-nonexistent-helper.sock"),
                "ping",
                &[],
                Duration::from_millis(200),
            ))
            .unwrap_err();
        assert_eq!(err.code, "helper_missing");
        assert!(err.hint.is_some());
    }

    #[test]
    fn call_roundtrip_over_temp_socket() {
        // 起一个假助手：读一行、回一行 —— 验证协议编码/解码与超时链路。
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("pc-helper-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("h.sock");
            let _ = std::fs::remove_file(&sock);
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let server = tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let req: HelperRequest = serde_json::from_str(line.trim()).unwrap();
                assert_eq!(req.cmd, "dns");
                assert_eq!(req.args, vec!["on".to_string()]);
                let resp = r#"{"ok":true,"code":0,"out":"ok","err":"","ms":3}"#;
                let mut w = reader.into_inner();
                w.write_all(format!("{resp}\n").as_bytes()).await.unwrap();
                w.flush().await.unwrap();
            });
            let resp = call(&sock, "dns", &["on".to_string()], Duration::from_secs(5))
                .await
                .unwrap();
            assert!(resp.ok);
            assert_eq!(resp.to_priv_result().out, "ok");
            server.await.unwrap();
            std::fs::remove_dir_all(&dir).ok();
        });
    }

    #[test]
    fn call_times_out_when_helper_hangs() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("pc-helper-hang-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("h.sock");
            let _ = std::fs::remove_file(&sock);
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let server = tokio::spawn(async move {
                let (_stream, _) = listener.accept().await.unwrap();
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
            let err = call(&sock, "ping", &[], Duration::from_millis(150))
                .await
                .unwrap_err();
            assert_eq!(err.code, "timeout");
            server.abort();
            std::fs::remove_dir_all(&dir).ok();
        });
    }
}
