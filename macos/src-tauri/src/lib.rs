//! ProxyCtl 后端入口。
//!
//! 模块分层（从下往上）：
//! - `error` / `dto`：错误类型与前后端数据契约；
//! - `config` / `settings` / `cli`：仓库根探测、本地设置持久化、调用 `proxyctl` CLI；
//! - `clash` / `helper` / `logs` / `sys`：三条数据来源（Clash API、特权助手 socket、内核日志、系统信息）；
//! - `state`：进程内缓存（Tauri managed state）；
//! - `commands`：24 个 `#[tauri::command]`；
//! - `events` / `power` / `tray`：后台轮询推事件、睡眠唤醒自愈、菜单栏托盘。
//!
//! 生命周期约定：**关窗口不退进程**（托盘常驻），只有托盘「退出」或前端 `quit_app` 才真的退出。

pub mod clash;
pub mod cli;
pub mod commands;
pub mod config;
pub mod dto;
pub mod error;
pub mod events;
pub mod helper;
pub mod logs;
pub mod power;
pub mod settings;
pub mod state;
pub mod sys;
pub mod tray;

use state::AppState;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // 已经开了一个实例：把主窗口叫出来，而不是再开一个进程。
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            commands::bootstrap,
            commands::snapshot,
            commands::list_nodes,
            commands::set_node_enabled,
            commands::switch_node,
            commands::set_mode,
            commands::close_connection,
            commands::test_nodes,
            commands::connections,
            commands::traffic_history,
            commands::route,
            commands::set_route,
            commands::set_process_route,
            commands::rules_update,
            commands::apply_config,
            commands::explain,
            commands::check_ai,
            commands::advise,
            commands::ask_ai,
            commands::ai_config_get,
            commands::ai_config_save,
            commands::doctor,
            commands::doctor_fix,
            commands::logs,
            commands::log_errors,
            commands::open_log_folder,
            commands::check_update,
            commands::helper,
            commands::helper_install,
            commands::helper_uninstall,
            commands::privileged,
            commands::settings,
            commands::save_settings,
            commands::open_main_window,
            commands::quit_app,
        ])
        .on_window_event(|window, event| match event {
            // 点红叉 = 收进托盘，不是退出。
            tauri::WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.hide();
            }
            // 面板是浮窗：点别处就收起来。
            tauri::WindowEvent::Focused(false) if window.label() == "panel" => {
                let _ = window.hide();
            }
            _ => {}
        })
        .setup(|app| {
            // 纯菜单栏模式（macOS）：不出现在 Dock / ⌘Tab，只留菜单栏托盘图标。
            // 放在建托盘和显示窗口之前，省得 Dock 图标闪一下。
            // 其余行为一概不变——关窗口仍只是收进托盘，⌘Q 与托盘「退出」仍是真退出。
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let handle = app.handle().clone();

            // 托盘先建：即使下面探测失败，用户也还有入口。
            if let Err(e) = tray::build(&handle) {
                eprintln!("[proxyctl] 建托盘失败：{e}");
            }

            let settings = app.state::<AppState>().settings();
            tray::apply_settings(&handle, &settings);

            // 事件循环全部跑在 tauri 的 async runtime 上，出错只打日志不退出。
            events::spawn_all(handle.clone());

            // 睡眠唤醒自愈：墙钟跳变检测 + `proxyctl wake`（默认只压日志，不重启内核）。
            power::spawn_wake_loop(handle.clone());

            // 启动即显示主窗口：双击 App 后如果只有菜单栏图标，用户会以为没启动。
            // 关掉窗口只是收进托盘（见上面的 CloseRequested），所以这里不需要「只开一次」。
            // 仓库根探测失败时主窗口里的设置页会引导用户指路径，同样要显示。
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.set_focus();
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("构建 ProxyCtl 失败")
        .run(|app, event| {
            // Dock 图标被点（窗口全在托盘里）→ 把主窗口叫回来，这是菜单栏应用的惯例。
            if let tauri::RunEvent::Reopen { .. } = event {
                tray::show_main(app);
            }
            // 这里故意不 prevent_exit：
            // - code:None 只在**所有窗口都销毁**时才发（tauri-runtime-wry 里 windows 空了才回调），
            //   而关窗口走的是上面的 CloseRequested（prevent_close + hide，窗口不销毁），
            //   所以真出现这个事件说明窗口异常没了，退出才是对的；
            // - code:Some(0) 来自 quit_app 的 app.exit(0)，那是用户明确要退。
            // 另外 Cmd+Q 走 NSApp terminate:，根本不经过 ExitRequested，别指望在这里拦。
        });
}
