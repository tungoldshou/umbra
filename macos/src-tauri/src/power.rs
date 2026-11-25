//! 睡眠 / 唤醒自愈。
//!
//! 为什么不用 NSWorkspace / IOKit 的睡眠通知：那要给 Tauri 加 Objective-C 绑定
//! （新依赖 + unsafe + 还得跑在正确的 run loop 上），而这里只想知道「刚睡醒」。
//! 于是用了更笨、也更稳的办法 —— **墙钟跳变**：
//!
//! - 进程睡着时被系统整体冻结，`Instant`（mach_absolute_time）停住不走；
//! - `SystemTime`（墙钟）却一直在走；
//! - 所以 1s 一次的心跳只要看到「墙钟跳了 ≥5s」，就说明刚从一个 ≥5s 的睡眠里回来。
//!
//! 醒来后调 `proxyctl wake --gap N --json`（不需要 root）。默认**只压日志、不动内核**：
//! 睡眠会掐断 hy2 的 QUIC 会话和 DoH 的 http2 连接，醒来后那批半死连接只会刷
//! i/o timeout / stateless reset（2026-10-30 那波 3,700 条报错就是它们刷出来的），
//! 压回日志上限就能把噪音收掉。sing-box 1.12.x 没有热重载 outbound 的接口，
//! 想真正重建连接只能重启内核；而 App 以普通用户运行，TUN 模式下无权重启，
//! 所以这里不假装「热重载传输层」。需要异常自动重启时用 CLI：
//! `proxyctl wake --restart-if-unhealthy`（先探测，确实不通才预检重启 + 回滚）。
//!
//! 节流：一次睡眠通常跟着好几轮 DarkWake（醒来十几秒又睡回去），所以两次自愈之间
//! 至少隔 `COOLDOWN`，别把压日志当心跳打。

use std::time::{Duration, Instant, SystemTime};

use tauri::{AppHandle, Emitter, Manager};

use crate::dto::WakeOutcome;
use crate::state::AppState;

/// 心跳间隔。
const TICK: Duration = Duration::from_secs(1);
/// 墙钟跳变超过这么久才算「睡过一觉」（NTP 校时也会跳，但不会跳 5 秒）。
const WAKE_GAP: Duration = Duration::from_secs(5);
/// 两次唤醒自愈的最小间隔。
const COOLDOWN: Duration = Duration::from_secs(60);
/// `proxyctl wake` 的超时：只压日志 + 刷新快照（大日志原地截断也不慢），30s 足够。
const HEAL_TIMEOUT: Duration = Duration::from_secs(30);

/// 起一个后台心跳：检测到睡眠唤醒就调 `proxyctl wake` 自愈，并推 `power` 事件给前端。
pub fn spawn_wake_loop(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last = SystemTime::now();
        let mut last_heal: Option<Instant> = None;
        loop {
            tokio::time::sleep(TICK).await;
            let now = SystemTime::now();
            let slept = detect_wake(last, now, last_heal.map(|t| t.elapsed()));
            last = now;
            if let Some(slept) = slept {
                last_heal = Some(Instant::now());
                heal(&app, slept).await;
            }
        }
    });
}

/// 心跳判定：返回 `Some(睡过的时长)` 表示该跑一次唤醒自愈了。
///
/// - 墙钟往回拨（NTP 校时 / 手动改时间）：不是唤醒，忽略这次跳变；
/// - 没跳够 `WAKE_GAP`：只是普通心跳；
/// - 刚自愈过（不足 `COOLDOWN`）：DarkWake 连着来，别重复 reload。
fn detect_wake(
    prev: SystemTime,
    now: SystemTime,
    since_heal: Option<Duration>,
) -> Option<Duration> {
    let slept = now.duration_since(prev).ok()?;
    if slept < WAKE_GAP {
        return None;
    }
    if since_heal.is_some_and(|gap| gap < COOLDOWN) {
        return None;
    }
    Some(slept)
}

/// 调一次 `proxyctl wake`，结果推给前端。失败只打一行日志，绝不退出。
async fn heal(app: &AppHandle, slept: Duration) {
    let cli = app.state::<AppState>().cli();
    let args = vec![
        "wake".to_string(),
        "--gap".to_string(),
        slept.as_secs().to_string(),
        "--json".to_string(),
    ];
    let outcome = match cli.run_json(&args, HEAL_TIMEOUT).await {
        Ok(value) => WakeOutcome::from_json(&value, slept.as_secs()),
        Err(e) => {
            eprintln!("[proxyctl] 唤醒自愈失败：{e}");
            WakeOutcome::failed(slept.as_secs(), e.to_string())
        }
    };
    // 如实记录这次到底做了什么：默认路径只压日志，skipped 会写清「没动内核」的原因；
    // reloaded 只可能来自 CLI 的 --restart-if-unhealthy（App 没传这个开关）。
    if outcome.reloaded {
        println!(
            "[proxyctl] 睡眠 {}s 后检测到网络不通，CLI 已预检重启内核",
            slept.as_secs()
        );
    } else if !outcome.skipped.is_empty() {
        println!(
            "[proxyctl] 睡眠 {}s 后未重启内核：{}",
            slept.as_secs(),
            outcome.skipped
        );
    }
    if outcome.trimmed > 0 {
        println!("[proxyctl] 唤醒后压缩日志 {} 字节", outcome.trimmed);
    }
    if !outcome.error.is_empty() {
        eprintln!("[proxyctl] 唤醒自愈失败：{}", outcome.error);
    }
    let _ = app.emit("power", &outcome);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    #[test]
    fn normal_tick_is_not_a_wake() {
        let prev = base();
        let now = prev + TICK;
        assert_eq!(detect_wake(prev, now, None), None);
    }

    #[test]
    fn thirty_second_gap_is_a_wake() {
        let prev = base();
        let now = prev + Duration::from_secs(30);
        assert_eq!(detect_wake(prev, now, None), Some(Duration::from_secs(30)));
    }

    #[test]
    fn gap_exactly_at_threshold_counts() {
        let prev = base();
        let now = prev + WAKE_GAP;
        assert_eq!(detect_wake(prev, now, None), Some(WAKE_GAP));
    }

    #[test]
    fn cooldown_swallows_followup_darkwakes() {
        let prev = base();
        let now = prev + Duration::from_secs(30);
        assert_eq!(
            detect_wake(prev, now, Some(COOLDOWN - Duration::from_secs(1))),
            None
        );
        assert_eq!(
            detect_wake(prev, now, Some(COOLDOWN)),
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn backwards_clock_is_ignored() {
        let prev = base();
        let now = prev - Duration::from_secs(10);
        assert_eq!(detect_wake(prev, now, None), None);
    }
}
