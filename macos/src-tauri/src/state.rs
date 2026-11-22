//! 全局状态（Tauri managed state）。
//!
//! 里面存的东西分两类：
//! - **配置类**（settings / paths / python）：进程生命周期内基本不变，改设置后重建；
//! - **缓存类**（snapshot / traffic / helper / log_offset）：给事件循环和窗口首帧用，
//!   避免「打开面板时白屏等 2 秒」。
//!
//! 锁用 std::sync::RwLock（不是 tokio 的）：临界区都是内存读写，没有 await，
//! 用异步锁反而要小心 Send。**绝不跨 await 持锁**。

use crate::cli::{detect_python, Cli, PythonInfo};
use crate::config::{detect_root, Paths};
use crate::dto::{HelperState, Snapshot, TrafficSample};
use crate::error::AppResult;
use crate::settings::Settings;
use std::collections::VecDeque;
use std::sync::RwLock;

/// 流量环形缓冲长度：5 分钟一个采样点 → 720 条 = 60 小时，够画 24h 曲线。
pub const TRAFFIC_CAP: usize = 720;

#[derive(Debug)]
struct Core {
    settings: Settings,
    paths: Paths,
    python: Option<PythonInfo>,
    /// 上次 bootstrap/status 的解析结果，事件循环直接复用。
    snapshot: Option<Snapshot>,
    traffic: VecDeque<TrafficSample>,
    helper: HelperState,
    log_offset: u64,
}

pub struct AppState {
    core: RwLock<Core>,
    /// 设置是「读-改-写」：两个 save_settings 并发时，各自读到同一份旧值再各自落盘，
    /// 后写的会静默吃掉先写的改动（快速连点设置开关就会丢）。整个读改写过程持这把锁。
    settings_lock: tokio::sync::Mutex<()>,
}

impl AppState {
    /// 启动时探测一次：根目录 + 解释器。探测失败不 panic —— 应用要能起来，
    /// 让用户在设置页里手动指路径。
    pub fn new() -> Self {
        let settings = Settings::load();
        let paths = detect_root(settings.root.as_deref()).unwrap_or_else(|_| {
            // 兜底：用当前工作目录，至少能在 dev 模式下跑起来。
            std::env::current_dir()
                .map(Paths::new)
                .unwrap_or_else(|_| Paths::new("."))
        });
        let python = detect_python(settings.python.as_deref()).ok();
        Self {
            core: RwLock::new(Core {
                settings,
                paths,
                python,
                snapshot: None,
                traffic: VecDeque::new(),
                helper: HelperState::default(),
                log_offset: 0,
            }),
            settings_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// 拿设置写锁：返回的 guard 活到本次读改写结束。
    pub async fn lock_settings(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.settings_lock.lock().await
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Core> {
        self.core.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Core> {
        self.core.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn settings(&self) -> Settings {
        self.read().settings.clone()
    }

    pub fn paths(&self) -> Paths {
        self.read().paths.clone()
    }

    pub fn python(&self) -> Option<PythonInfo> {
        self.read().python.clone()
    }

    /// 解释器路径（探测失败时给个占位，让 spawn 报出可读的错误而不是 panic）。
    pub fn python_path(&self) -> std::path::PathBuf {
        self.read()
            .python
            .as_ref()
            .map(|p| p.path.clone())
            .unwrap_or_else(|| std::path::PathBuf::from("/usr/bin/python3"))
    }

    pub fn cli(&self) -> Cli {
        let core = self.read();
        let python = core
            .python
            .as_ref()
            .map(|p| p.path.clone())
            .unwrap_or_else(|| std::path::PathBuf::from("/usr/bin/python3"));
        Cli::new(core.paths.root.clone(), python)
    }

    /// 改完设置后重新探测根目录/解释器；返回生效后的设置。
    ///
    /// 根目录探测失败 → 报错（用户指错了目录，必须让他知道）；
    /// 解释器探测失败 → **不报错**，沿用旧解释器：用户可能只是想先存下根目录，
    /// 装完 python 再回来；这里把错误留在 `python_error` 里给设置页提示。
    pub fn reinit(&self, settings: Settings) -> AppResult<Settings> {
        let paths = detect_root(settings.root.as_deref())?;
        let python = detect_python(settings.python.as_deref()).ok();
        let log_len = std::fs::metadata(paths.singbox_log())
            .map(|m| m.len())
            .unwrap_or(0);
        let mut core = self.write();
        core.paths = paths;
        if python.is_some() {
            core.python = python;
        }
        core.settings = settings;
        // 换了仓库根，旧快照失效；日志偏移要按新文件的实际长度重置。
        // 以前固定写 0，等于把整份历史日志（最大 8MB、几万行）当增量重推一次。
        core.snapshot = None;
        core.log_offset = log_len;
        core.traffic.clear();
        Ok(core.settings.clone())
    }

    pub fn set_settings(&self, settings: Settings) {
        self.write().settings = settings;
    }

    pub fn cached_snapshot(&self) -> Option<Snapshot> {
        self.read().snapshot.clone()
    }

    pub fn cache_snapshot(&self, snap: &Snapshot) {
        self.write().snapshot = Some(snap.clone());
    }

    pub fn cached_helper(&self) -> HelperState {
        self.read().helper.clone()
    }

    pub fn cache_helper(&self, state: &HelperState) {
        self.write().helper = state.clone();
    }

    /// 追加流量采样（同 `at` 的样本覆盖而不是重复插，事件循环抖动时不画双点）。
    pub fn push_traffic(&self, samples: Vec<TrafficSample>) {
        let mut core = self.write();
        for s in samples {
            if let Some(last) = core.traffic.back_mut() {
                if last.at == s.at {
                    *last = s;
                    continue;
                }
            }
            core.traffic.push_back(s);
        }
        while core.traffic.len() > TRAFFIC_CAP {
            core.traffic.pop_front();
        }
    }

    /// 最近的流量采样（旧→新）。前端首帧画图直接用它，不用等下一次轮询。
    pub fn traffic(&self, limit: usize) -> Vec<TrafficSample> {
        let core = self.read();
        let skip = core.traffic.len().saturating_sub(limit);
        core.traffic.iter().skip(skip).cloned().collect()
    }

    pub fn log_offset(&self) -> u64 {
        self.read().log_offset
    }

    pub fn set_log_offset(&self, offset: u64) {
        self.write().log_offset = offset;
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at: &str, down: u64) -> TrafficSample {
        TrafficSample {
            at: at.to_string(),
            down,
            up: 0,
            conns: 1,
            node: "n".into(),
            delay: None,
            down_rate: 0.0,
            up_rate: 0.0,
        }
    }

    #[test]
    fn state_boots_even_without_proxyctl_root() {
        let st = AppState::new();
        // 不 panic 就算过：根目录/解释器都可能探测不到。
        assert!(!st.paths().root.display().to_string().is_empty());
        assert_eq!(st.settings().poll.snapshot, 3);
    }

    #[test]
    fn traffic_dedupes_same_timestamp_and_caps_length() {
        let st = AppState::new();
        st.push_traffic(vec![sample("t1", 1), sample("t1", 99)]);
        let t = st.traffic(10);
        assert_eq!(t.len(), 1, "同一时刻只留一条");
        assert_eq!(t[0].down, 99, "后到的覆盖先到的");

        let batch: Vec<TrafficSample> = (0..TRAFFIC_CAP + 20)
            .map(|i| sample(&format!("t{i}"), i as u64))
            .collect();
        st.push_traffic(batch);
        assert_eq!(st.traffic(TRAFFIC_CAP + 100).len(), TRAFFIC_CAP);
        // 最新的在最后
        let last = st.traffic(1);
        assert_eq!(last[0].down, (TRAFFIC_CAP + 19) as u64);
    }

    #[test]
    fn traffic_limit_takes_tail() {
        let st = AppState::new();
        st.push_traffic((0..5).map(|i| sample(&format!("t{i}"), i)).collect());
        let t = st.traffic(2);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].down, 3);
        assert_eq!(t[1].down, 4);
    }

    #[test]
    fn settings_roundtrip_through_state() {
        let st = AppState::new();
        let mut s = st.settings();
        s.theme = "light".into();
        st.set_settings(s.clone());
        assert_eq!(st.settings().theme, "light");
    }
}
