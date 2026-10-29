//! 一点 macOS 系统小工具：进程运行时长、时间戳。
//!
//! 为什么不用 libc 的 sysctl(KERN_PROC_PID)：kinfo_proc 的布局随系统版本变，
//! 一旦对不上就是 UB；而 `ps -p PID -o etime=` 稳定、只读、5ms 返回，够用。

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// 解析 `ps -o etime=` 的输出：
/// - `MM:SS`（不足 1 小时）
/// - `HH:MM:SS`
/// - `DD-HH:MM:SS`（超过 1 天，macOS 就长这样，比如 `05-21:40:30`）
pub fn parse_etime(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.trim().parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let num = |s: &str| s.trim().parse::<u64>().ok();
    let (h, m, sec) = match parts.len() {
        2 => (0, num(parts[0])?, num(parts[1])?),
        3 => (num(parts[0])?, num(parts[1])?, num(parts[2])?),
        _ => return None,
    };
    if m > 59 || sec > 60 {
        return None;
    }
    Some(days * 86_400 + h * 3_600 + m * 60 + sec)
}

/// 问系统要进程运行秒数。进程不在/pid 无效 → None（不报错，前端显示 "—"）。
pub async fn process_etime(pid: u32) -> Option<u64> {
    let out = tokio::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "etime="])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_etime(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_three_etime_forms() {
        assert_eq!(parse_etime("05:07"), Some(307));
        assert_eq!(parse_etime("01:05:07"), Some(3907));
        assert_eq!(
            parse_etime("05-21:40:30"),
            Some(5 * 86_400 + 21 * 3600 + 40 * 60 + 30)
        );
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse_etime(""), None);
        assert_eq!(parse_etime("nonsense"), None);
        assert_eq!(parse_etime("1:99"), None);
    }

    #[test]
    fn now_is_reasonable() {
        // 2020-01-01 之后
        assert!(now_unix() > 1_577_836_800.0);
    }
}
