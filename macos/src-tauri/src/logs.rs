//! 内核日志：读 runtime/sing-box.log 的尾巴，以及增量跟随。
//!
//! 这个文件能到 18MB，所以：
//! - `tail(n)` 只读最后一段（按块从尾部往前读，不整个读进内存）；
//! - `follow` 记住上次读到的字节偏移，每次只读新增部分（日志轮转/文件变小时自动回到开头）。

use crate::cli::parse_log_line;
use crate::dto::LogEntry;
use crate::error::{AppError, AppResult};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// 从尾部读日志的窗口大小：一次 64KB，够 500 行。
const CHUNK: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct LogSource {
    pub path: PathBuf,
}

impl LogSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    /// 最后 n 行，解析成 LogEntry（按文件顺序，旧的在前）。
    pub fn tail(&self, n: usize) -> AppResult<Vec<LogEntry>> {
        if n == 0 {
            return Ok(Vec::new());
        }
        let mut file = std::fs::File::open(&self.path)
            .map_err(|e| AppError::io(&format!("打开 {}", self.path.display()), e))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len == 0 {
            return Ok(Vec::new());
        }

        // 从尾部往前攒，直到行数够或者读到头。
        let mut window = CHUNK;
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let start = len.saturating_sub(window);
            file.seek(SeekFrom::Start(start))
                .map_err(|e| AppError::io("定位日志文件", e))?;
            buf.clear();
            file.read_to_end(&mut buf)
                .map_err(|e| AppError::io("读取日志文件", e))?;
            let line_count = buf.iter().filter(|b| **b == b'\n').count();
            if start == 0 || line_count > n {
                break;
            }
            window = (window * 2).min(len);
        }

        let text = String::from_utf8_lossy(&buf);
        let mut lines: Vec<&str> = text.lines().collect();
        // 窗口起点可能切在一行中间，第一条丢掉（除非正好读到文件头）。
        if window < len && !lines.is_empty() {
            lines.remove(0);
        }
        let take = lines.len().saturating_sub(n);
        Ok(lines[take..]
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| parse_log_line(l))
            .collect())
    }

    /// 从 `offset` 开始读新增的行，返回 (行, 新偏移)。
    /// 文件变小说明被原地截断（trim_log 超过 8MB 会压掉前 25%）：只回读最后
    /// 256KB，而不是整份 6MB —— 否则界面会突然多出几万条重复日志。
    pub fn follow(&self, offset: u64) -> AppResult<(Vec<LogEntry>, u64)> {
        const TAIL_ON_TRUNCATE: u64 = 256 * 1024;
        let mut file = std::fs::File::open(&self.path)
            .map_err(|e| AppError::io(&format!("打开 {}", self.path.display()), e))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let truncated = len < offset;
        let start = if truncated {
            len.saturating_sub(TAIL_ON_TRUNCATE)
        } else {
            offset
        };
        if len == start {
            return Ok((Vec::new(), len));
        }
        file.seek(SeekFrom::Start(start))
            .map_err(|e| AppError::io("定位日志文件", e))?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)
            .map_err(|e| AppError::io("读取日志文件", e))?;
        // 只处理到最后一个换行，剩下的半行留到下次（否则会重复/截断）。
        let Some(last_nl) = buf.iter().rposition(|b| *b == b'\n') else {
            return Ok((Vec::new(), start));
        };
        let consumed = &buf[..=last_nl];
        let text = String::from_utf8_lossy(consumed);
        let mut lines: Vec<&str> = text.lines().collect();
        // 截断后的回读起点可能落在一行中间，第一条不是完整日志，丢掉。
        if truncated && start > 0 && !lines.is_empty() {
            lines.remove(0);
        }
        let entries: Vec<LogEntry> = lines
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .map(parse_log_line)
            .collect();
        Ok((entries, start + consumed.len() as u64))
    }

    /// 当前文件字节数；日志文件不存在时算 0（还没启动过内核是正常情况）。
    pub fn len(&self) -> u64 {
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn open_folder(&self) -> AppResult<()> {
        let dir = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        if !dir.exists() {
            return Err(AppError::not_found(format!(
                "目录不存在：{}",
                dir.display()
            )));
        }
        // 用 open 而不是 Finder AppleScript：不需要额外权限，也不会弹授权框。
        std::process::Command::new("/usr/bin/open")
            .arg(&dir)
            .spawn()
            .map_err(|e| AppError::io("打开日志目录失败", e))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fixture(name: &str, body: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pc-logs-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("sing-box.log");
        std::fs::write(&p, body).unwrap();
        (dir, p)
    }

    const SAMPLE: &str =
        "+0800 2026-10-29 02:05:09 \u{1b}[31mERROR\u{1b}[0m [abc 1m30s] router: boom\n\
+0800 2026-10-29 02:05:10 \u{1b}[32mINFO\u{1b}[0m [abc 1m31s] inbound: ok\n\
--- proxyctl up 2026-10-29 02:14:14 ---\n\
+0800 2026-10-29 02:14:15 \u{1b}[33mWARN\u{1b}[0m [def 1s] dns: slow\n";

    #[test]
    fn tail_returns_last_lines_oldest_first() {
        let (dir, p) = fixture("tail", SAMPLE);
        let src = LogSource::new(&p);
        let all = src.tail(10).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].level, "ERROR");
        assert_eq!(all[3].level, "WARN");
        let last2 = src.tail(2).unwrap();
        assert_eq!(last2.len(), 2);
        assert_eq!(last2[0].message, "--- proxyctl up 2026-10-29 02:14:14 ---");
        assert_eq!(last2[1].level, "WARN");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn tail_handles_empty_and_missing() {
        let (dir, p) = fixture("empty", "");
        assert!(LogSource::new(&p).tail(5).unwrap().is_empty());
        let err = LogSource::new(dir.join("nope.log")).tail(5).unwrap_err();
        assert_eq!(err.code, "io");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn follow_reads_only_new_bytes() {
        let (dir, p) = fixture("follow", "line one\n");
        let src = LogSource::new(&p);
        let (first, off) = src.follow(0).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(off, "line one\n".len() as u64);

        std::fs::OpenOptions::new()
            .append(true)
            .open(&p)
            .unwrap()
            .write_all(b"+0800 2026-10-29 02:20:00 ERROR [x 1s] new problem\n")
            .unwrap();
        let (second, off2) = src.follow(off).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].level, "ERROR");
        assert_eq!(second[0].message, "new problem");
        assert!(off2 > off);
        // 再跟一次没新增
        assert!(src.follow(off2).unwrap().0.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn follow_resets_after_truncation() {
        let (dir, p) = fixture("trunc", "aaaaaaaaaa\nbbbbbbbbbb\n");
        let src = LogSource::new(&p);
        let (_, off) = src.follow(0).unwrap();
        assert!(off > 10);
        std::fs::write(&p, "short\n").unwrap();
        let (lines, off2) = src.follow(off).unwrap();
        assert_eq!(lines.len(), 1, "文件变短时回读尾部，不能漏行");
        assert_eq!(off2, 6);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn follow_ignores_partial_last_line() {
        let (dir, p) = fixture("partial", "complete\nhalf");
        let src = LogSource::new(&p);
        let (lines, off) = src.follow(0).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(off, "complete\n".len() as u64);
        std::fs::remove_dir_all(dir).ok();
    }
}
