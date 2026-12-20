//! proxyctl-ops: 测速/调参/规则集更新/统计/备份快照/自更新/体检/看门狗/VPS 监控。

pub mod backup;
pub mod bench;
pub mod doctor;
pub mod monitor_vps;
pub mod rules;
pub mod stats;
pub mod update;
pub mod watchdog;

pub(crate) mod util;
