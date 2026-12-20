//! proxyctl-core: 配置模型、sing-box 渲染、冷热 apply、规则解释、Clash API 与日志分析。

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod apply;
pub mod clash;
pub mod config;
pub mod io_utils;
pub mod log_parse;
pub mod paths;
pub mod render;
pub mod routing;

pub use paths::Paths;
