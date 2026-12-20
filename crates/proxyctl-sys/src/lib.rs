//! proxyctl-sys: 平台原生控制（macOS 为主 + Linux 兼容）与特权助手 helperd。
//!
//! 模块划分：
//! * [`platform`]：OS/架构/uid/root 探测，统一的外部命令执行（超时杀进程组）；
//! * [`proc`]：内核（sing-box）进程生命周期、版本/端口/日志、受信任内核校验；
//! * [`sysproxy`]：系统代理开启/还原（macOS `networksetup` + Linux `gsettings`/`env.sh`）；
//! * [`tun_dns`]：TUN 接口与系统 DNS 接管/还原（备份权限/防投毒/失败保留不变量）；
//! * [`service`]：开机自启 LaunchAgent / systemd 封装、特权助手 plist 渲染；
//! * [`helperd`]：特权助手 socket 服务/客户端、命令白名单、审计、安装/卸载/状态。

pub mod helperd;
pub mod platform;
pub mod proc;
pub mod service;
pub mod sysproxy;
pub mod tun_dns;

pub use proxyctl_core::VERSION;
