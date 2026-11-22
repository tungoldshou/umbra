//! 后台事件循环：把轮询结果推给前端（事件名与 backend.ts 的 BackendEvent 一致）。
//!
//! | 事件          | 频率                  | 负载                 |
//! |---------------|-----------------------|----------------------|
//! | `snapshot`    | settings.poll.snapshot（默认 3s） | Snapshot |
//! | `traffic`     | 1s（Clash /traffic 推流）         | Rates    |
//! | `connections` | settings.poll.connections（2s，**仅主窗口可见时**） | ConnectionsPayload |
//! | `logs`        | settings.poll.logs（500ms，增量）  | LogEntry[] |
//! | `helper`      | 15s，且状态变化时才发               | HelperState |
//!
//! 设计取舍：
//! - 全部用「循环 + sleep」而不是 setInterval：Rust 侧没有定时器泄漏问题，
//!   而且每轮都能重新读设置（改完轮询间隔立即生效）。
//! - 出错只打日志不退出：内核重启、配置损坏都是常态，循环必须活到进程结束。
//! - `nudge()` 让命令执行完立刻推一帧，用户点「启动」不会等 3 秒才变绿。

use crate::clash::{parse_traffic_line, Clash, LineBuffer};
use crate::commands::{query_helper, snapshot_now};
use crate::config::{clash_controller, load_secret, NodesFile};
use crate::dto::HelperState;
use crate::logs::LogSource;
use crate::state::AppState;
use once_cell::sync::Lazy;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

/// 命令改完状态后叫醒事件循环（select! 里等它）。
pub static NUDGE: Lazy<Notify> = Lazy::new(Notify::new);

pub fn nudge(_app: &AppHandle) {
    // notify_waiters() 不保存 permit：如果命令在事件循环刚进入 sleep 之前调用，
    // 这次唤醒就丢了，用户点「启动」要等满一个轮询周期才看到变化。
    // notify_one() 会留一个 permit 给下一次 notified()。
    NUDGE.notify_one();
}

/// 启动所有事件循环。只在 setup 里调一次。
pub fn spawn_all(app: AppHandle) {
    spawn_snapshot_loop(app.clone());
    spawn_traffic_loop(app.clone());
    spawn_connections_loop(app.clone());
    spawn_logs_loop(app.clone());
    spawn_helper_loop(app);
}

fn interval_of(app: &AppHandle, pick: fn(&crate::dto::PollSettings) -> u64, min: u64) -> u64 {
    let state = app.state::<AppState>();
    let s = state.settings();
    pick(&s.poll).max(min)
}

// ---------------------------------------------------------------- snapshot

fn spawn_snapshot_loop(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        // 启动时先推一帧，面板打开就有数据。
        push_snapshot(&app).await;
        loop {
            let secs = interval_of(&app, |p| p.snapshot, 1);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(secs)) => {}
                _ = NUDGE.notified() => {}
            }
            push_snapshot(&app).await;
        }
    });
}

async fn push_snapshot(app: &AppHandle) {
    let state = app.state::<AppState>();
    match snapshot_now(&state, false).await {
        Ok(snap) => {
            // 托盘标题/菜单状态跟着快照走：内核起停、切节点都能立刻反映到菜单栏。
            crate::tray::update_status(app, &snap);
            let _ = app.emit("snapshot", &snap);
        }
        Err(e) => {
            // 内核没跑时 status 仍应成功；失败多半是仓库根/解释器没了，日志里留痕即可。
            eprintln!("[proxyctl] snapshot 事件跳过：{e}");
        }
    }
}

// ---------------------------------------------------------------- traffic（1s 推流）

fn spawn_traffic_loop(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut backoff = 1u64;
        loop {
            let client = {
                let state = app.state::<AppState>();
                let paths = state.paths();
                let port = NodesFile::load(&paths.nodes_json())
                    .map(|n| n.client.api_port)
                    .unwrap_or(10813);
                Clash::new(&clash_controller(&paths, port), load_secret(&paths)).ok()
            };
            let Some(clash) = client else {
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(15);
                continue;
            };

            match clash.traffic_stream().await {
                Ok(mut stream) => {
                    backoff = 1;
                    let mut lines = LineBuffer::new();
                    use futures_util::StreamExt;
                    while let Some(chunk) = stream.next().await {
                        let Ok(bytes) = chunk else { break };
                        for line in lines.push(&bytes) {
                            if let Some(rates) = parse_traffic_line(&line) {
                                let _ = app.emit("traffic", &rates);
                            }
                        }
                    }
                    // 流断了（内核重启/切网）→ 1s 后重连
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(e) => {
                    // 内核没跑是正常状态，不要刷屏：退避到 15s 再试。
                    eprintln!("[proxyctl] traffic 流连不上：{e}");
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(15);
                }
            }
        }
    });
}

// ---------------------------------------------------------------- connections（按需）

fn spawn_connections_loop(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let secs = interval_of(&app, |p| p.connections, 1);
            tokio::time::sleep(Duration::from_secs(secs)).await;

            // 两个窗口都不可见就不查：连接列表没人看，白烧 CPU。
            if !any_window_visible(&app) {
                continue;
            }
            let client = {
                let state = app.state::<AppState>();
                let paths = state.paths();
                let port = NodesFile::load(&paths.nodes_json())
                    .map(|n| n.client.api_port)
                    .unwrap_or(10813);
                Clash::new(&clash_controller(&paths, port), load_secret(&paths)).ok()
            };
            let Some(clash) = client else { continue };
            match clash.connections().await {
                Ok(payload) => {
                    let _ = app.emit("connections", &payload);
                }
                Err(_) => {
                    // 内核没跑：静默跳过，别把 UI 刷成一片红。
                }
            }
        }
    });
}

fn any_window_visible(app: &AppHandle) -> bool {
    ["main", "panel"].iter().any(|label| {
        app.get_webview_window(label)
            .and_then(|w| w.is_visible().ok())
            .unwrap_or(false)
    })
}

// ---------------------------------------------------------------- logs（增量）

fn spawn_logs_loop(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        // 从当前文件末尾开始跟，不要一上来就把 18MB 历史推给前端。
        {
            let state = app.state::<AppState>();
            let src = LogSource::new(state.paths().singbox_log());
            // 启动时从文件末尾开始跟，别把 18MB 历史日志当增量推给前端。
            state.set_log_offset(src.len());
        }
        loop {
            let ms = interval_of(&app, |p| p.logs, 100);
            tokio::time::sleep(Duration::from_millis(ms)).await;

            let state = app.state::<AppState>();
            let paths = state.paths();
            let src = LogSource::new(paths.singbox_log());
            if !src.exists() {
                continue;
            }
            let offset = state.log_offset();
            match src.follow(offset) {
                Ok((entries, new_offset)) => {
                    state.set_log_offset(new_offset);
                    if !entries.is_empty() {
                        let _ = app.emit("logs", &entries);
                    }
                }
                Err(e) => eprintln!("[proxyctl] 读日志失败：{e}"),
            }
        }
    });
}

// ---------------------------------------------------------------- helper（状态变化才发）

fn spawn_helper_loop(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last: Option<HelperState> = None;
        loop {
            let state = app.state::<AppState>();
            let now = query_helper(&state).await;
            state.cache_helper(&now);
            if last.as_ref() != Some(&now) {
                let _ = app.emit("helper", &now);
                last = Some(now);
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudge_does_not_panic_without_runtime() {
        // notify_waiters 在没人等待时是空操作，这里只验证不 panic。
        NUDGE.notify_waiters();
    }
}
