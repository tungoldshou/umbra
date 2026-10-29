//! 统一错误类型。
//!
//! 前端只认 `{code, message, hint}`（见 macos/src/lib/types.ts 的 AppError），
//! 所以所有命令都返回 `Result<T, AppError>`；Tauri 会把 Err 的值原样序列化给 JS，
//! 前端 toast 里直接能拿到 code 做分支（比如 helper_missing 就引导装助手）。
//!
//! 约定：code 是稳定的短标识（前端可能 switch），message 是给人看的中文，
//! hint 是「下一步该干什么」，没有就 null。

use serde::{Deserialize, Serialize};

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppError {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

impl AppError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: None,
        }
    }

    /// 链式补 hint：`AppError::new(..).hint("跑 xxx")`。
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn helper_missing() -> Self {
        Self::new("helper_missing", "特权助手未安装或未运行")
            .hint("在「设置 → 特权助手」里点安装，或用 `sudo proxyctl helper install`")
    }

    pub fn cli_missing(root: &std::path::Path) -> Self {
        Self::new(
            "cli_missing",
            format!("找不到 proxyctl：{}", root.join("proxyctl").display()),
        )
        .hint("在「设置 → 通用 → 仓库根目录」里指向 proxyctl 所在目录")
    }

    pub fn python_missing() -> Self {
        Self::new("python_missing", "找不到可用的 python3（需要 3.9+）")
            .hint("装 Homebrew python3，或在「设置 → 通用」里指定解释器路径")
    }

    pub fn timeout(what: &str, secs: u64) -> Self {
        Self::new(
            "timeout",
            format!("{what}超时（{secs}s），内核或网络可能卡住了"),
        )
        .hint("稍后重试；如果一直这样，看看 `proxyctl doctor`")
    }

    pub fn parse(what: &str, detail: impl AsRef<str>) -> Self {
        let detail = detail.as_ref();
        let short: String = detail.chars().take(300).collect();
        Self::new("parse", format!("{what} 输出无法解析：{short}"))
            .hint("可能是 proxyctl 版本太旧（需要 0.3.x），或输出里混进了别的日志")
    }

    pub fn io(context: &str, e: impl std::fmt::Display) -> Self {
        Self::new("io", format!("{context}：{e}"))
    }

    pub fn clash_unreachable(detail: impl std::fmt::Display) -> Self {
        Self::new("clash_unreachable", format!("连不上 Clash API：{detail}"))
            .hint("内核没在跑，或者 Clash API 端口/密钥和 runtime/config.json 不一致")
    }

    pub fn invalid_arg(message: impl Into<String>) -> Self {
        Self::new("invalid_arg", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)?;
        if let Some(hint) = &self.hint {
            write!(f, "（{hint}）")?;
        }
        Ok(())
    }
}

impl std::error::Error for AppError {}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::new("io", e.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        AppError::new("parse", format!("JSON 解析失败：{e}"))
    }
}

impl From<reqwest::Error> for AppError {
    fn from(e: reqwest::Error) -> Self {
        AppError::clash_unreachable(e)
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::new("error", e.to_string())
    }
}

impl From<tauri::Error> for AppError {
    fn from(e: tauri::Error) -> Self {
        AppError::new("tauri", e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_with_all_three_fields() {
        let e = AppError::new("helper_missing", "没装助手").hint("装一下");
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["code"], "helper_missing");
        assert_eq!(v["message"], "没装助手");
        assert_eq!(v["hint"], "装一下");
    }

    #[test]
    fn hint_is_null_when_absent() {
        let e = AppError::new("io", "boom");
        let v = serde_json::to_value(&e).unwrap();
        assert!(v["hint"].is_null(), "前端类型是 string|null，不能缺字段");
    }

    #[test]
    fn display_includes_hint() {
        let e = AppError::new("x", "出了点事").hint("重试");
        assert_eq!(e.to_string(), "[x] 出了点事（重试）");
    }
}
