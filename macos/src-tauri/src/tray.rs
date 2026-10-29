//! 菜单栏托盘：图标 + 左键弹面板 + 右键菜单。
//!
//! 几个 macOS 上的坑：
//! - 托盘图必须用**模板图**（icon_as_template），否则深色菜单栏里看不清；
//! - 面板窗口是无边框置顶窗，位置得自己算：贴着托盘图标，越界要夹到屏幕工作区内；
//! - 左键默认会弹菜单，这里要 `show_menu_on_left_click(false)`，左键留给面板。

use crate::dto::{Settings, Snapshot};
use crate::state::AppState;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

pub const TRAY_ID: &str = "tray";
const GAP: f64 = 6.0;
const MARGIN: f64 = 4.0;

/// 面板/托盘定位用的矩形（全部物理像素）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// 算面板该放哪：托盘在屏幕上半部分就往下弹，下半部分就往上弹，然后夹进工作区。
pub fn panel_position(tray: PhysRect, panel_w: f64, panel_h: f64, work: PhysRect) -> (f64, f64) {
    let mut x = tray.x + tray.w / 2.0 - panel_w / 2.0;
    let tray_in_top_half = tray.y + tray.h / 2.0 < work.y + work.h / 2.0;
    let mut y = if tray_in_top_half {
        tray.y + tray.h + GAP
    } else {
        tray.y - panel_h - GAP
    };

    let min_x = work.x + MARGIN;
    let max_x = (work.x + work.w - panel_w - MARGIN).max(min_x);
    x = x.clamp(min_x, max_x);

    let min_y = work.y + MARGIN;
    let max_y = (work.y + work.h - panel_h - MARGIN).max(min_y);
    y = y.clamp(min_y, max_y);

    (x, y)
}

/// 把 Tauri 的 Rect（可能是 Logical 也可能是 Physical）统一成物理像素。
pub fn rect_to_physical(rect: &tauri::Rect, scale: f64) -> PhysRect {
    let (x, y) = match rect.position {
        tauri::Position::Physical(p) => (p.x as f64, p.y as f64),
        tauri::Position::Logical(p) => (p.x * scale, p.y * scale),
    };
    let (w, h) = match rect.size {
        tauri::Size::Physical(s) => (s.width as f64, s.height as f64),
        tauri::Size::Logical(s) => (s.width * scale, s.height * scale),
    };
    PhysRect { x, y, w, h }
}

fn tray_image() -> Option<Image<'static>> {
    // 编译期嵌进二进制：打包后不依赖资源路径，dev 和 .app 里行为一致。
    Image::from_bytes(include_bytes!("../icons/tray@2x.png")).ok()
}

/// 建托盘。在 setup 里调一次。
pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let panel_item = MenuItem::with_id(app, "panel", "显示面板", true, None::<&str>)?;
    let main_item = MenuItem::with_id(app, "main", "打开主窗口…", true, None::<&str>)?;
    let status_item = MenuItem::with_id(app, "status", "ProxyCtl 启动中…", false, None::<&str>)?;
    let up_item = MenuItem::with_id(app, "up", "启动（TUN 模式）", true, None::<&str>)?;
    let down_item = MenuItem::with_id(app, "down", "停止", true, None::<&str>)?;
    let restart_item = MenuItem::with_id(app, "restart", "重启内核", true, None::<&str>)?;
    let doctor_item = MenuItem::with_id(app, "doctor", "体检…", true, None::<&str>)?;
    let settings_item = MenuItem::with_id(app, "settings", "设置…", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出 ProxyCtl", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let sep3 = PredefinedMenuItem::separator(app)?;

    let menu = Menu::with_items(
        app,
        &[
            &panel_item,
            &main_item,
            &sep1,
            &status_item,
            &sep2,
            &up_item,
            &down_item,
            &restart_item,
            &sep3,
            &doctor_item,
            &settings_item,
            &quit_item,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("ProxyCtl")
        .show_menu_on_left_click(false)
        .icon_as_template(true)
        .on_menu_event(on_menu)
        .on_tray_icon_event(on_tray_event);
    if let Some(img) = tray_image() {
        builder = builder.icon(img);
    }
    builder.build(app)?;

    // 菜单项句柄留着，状态变了要改文案（"停止" 在没跑的时候应该灰掉）。
    app.manage(TrayMenu {
        status: status_item,
        up: up_item,
        down: down_item,
        restart: restart_item,
    });
    Ok(())
}

/// 存在 AppHandle 里的菜单项句柄。
pub struct TrayMenu {
    pub status: MenuItem<Wry>,
    pub up: MenuItem<Wry>,
    pub down: MenuItem<Wry>,
    pub restart: MenuItem<Wry>,
}

fn on_menu(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let app = app.clone();
    match event.id().as_ref() {
        "panel" => toggle_panel(&app, None),
        "main" => show_main(&app),
        "settings" => navigate(&app, "settings"),
        "doctor" => navigate(&app, "overview"),
        "up" | "down" | "restart" => {
            let action = event.id().as_ref().to_string();
            tauri::async_runtime::spawn(async move {
                let args: Vec<String> = if action == "up" {
                    vec!["--tun".into()]
                } else {
                    vec![]
                };
                let socket = crate::helper::socket_path();
                match crate::helper::call(&socket, &action, &args, crate::helper::EXEC_TIMEOUT)
                    .await
                {
                    Ok(resp) if resp.ok => {
                        crate::events::nudge(&app);
                    }
                    Ok(resp) => {
                        eprintln!(
                            "[proxyctl] 托盘 {} 失败：{}",
                            action,
                            resp.error.unwrap_or_else(|| "未知原因".into())
                        );
                        show_main(&app);
                    }
                    Err(e) => {
                        eprintln!("[proxyctl] 托盘 {} 失败：{e}", action);
                        show_main(&app);
                    }
                }
            });
        }
        "quit" => app.exit(0),
        _ => {}
    }
}

fn on_tray_event(tray: &tauri::tray::TrayIcon, event: TrayIconEvent) {
    if let TrayIconEvent::Click {
        button: MouseButton::Left,
        button_state: MouseButtonState::Up,
        rect,
        ..
    } = event
    {
        let app = tray.app_handle().clone();
        toggle_panel(&app, Some(rect));
    }
}

/// 显示/隐藏面板；给了 rect 就顺手把它挪到托盘图标下面。
fn toggle_panel(app: &AppHandle, rect: Option<tauri::Rect>) {
    let Some(panel) = app.get_webview_window("panel") else {
        return;
    };
    let visible = panel.is_visible().unwrap_or(false);
    if visible {
        let _ = panel.hide();
        return;
    }

    if let Some(rect) = rect {
        position_panel(app, &panel, &rect);
    }
    let _ = panel.show();
    let _ = panel.set_focus();
}

fn position_panel(app: &AppHandle, panel: &tauri::WebviewWindow, rect: &tauri::Rect) {
    // 托盘图标在哪块屏幕上就用哪块屏幕的工作区；拿不到就退回主屏。
    let cursor = app.cursor_position().ok();
    let monitor = cursor
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else { return };
    let scale = monitor.scale_factor();
    let tray = rect_to_physical(rect, scale);

    let wa = monitor.work_area();
    let work = PhysRect {
        x: wa.position.x as f64,
        y: wa.position.y as f64,
        w: wa.size.width as f64,
        h: wa.size.height as f64,
    };

    let size = panel
        .outer_size()
        .map(|s| (s.width as f64, s.height as f64))
        .unwrap_or((380.0 * scale, 560.0 * scale));
    let (x, y) = panel_position(tray, size.0, size.1, work);
    let _ = panel.set_position(tauri::PhysicalPosition::new(
        x.round() as i32,
        y.round() as i32,
    ));
}

/// 打开主窗口并跳到指定页面。
///
/// 前端的路由就是 `location.hash`（App.tsx 里监听 hashchange），所以直接改 hash 比
/// 发事件更靠谱：托盘菜单点「设置」就该落在设置页，而不是停在上一页。
fn navigate(app: &AppHandle, page: &str) {
    show_main(app);
    if let Some(win) = app.get_webview_window("main") {
        let js = format!("window.location.hash = '#/{page}';");
        if let Err(e) = win.eval(&js) {
            eprintln!("[proxyctl] 托盘跳转 {page} 失败：{e}");
        }
    }
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// 设置变了：托盘标题要不要显示、菜单项文案/可用状态。
pub fn apply_settings(app: &AppHandle, settings: &Settings) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if !settings.tray_title {
        let _ = tray.set_title(None::<&str>);
    }
    // 标题内容由 update_status 填（要知道当前节点/速率），这里只处理开关。
    if settings.tray_title {
        if let Some(snap) = app.state::<AppState>().cached_snapshot() {
            update_status(app, &snap);
        }
    }
}

/// 快照更新后刷新托盘：标题、tooltip、菜单里的状态行。
pub fn update_status(app: &AppHandle, snap: &Snapshot) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let settings = app.state::<AppState>().settings();

    let status_text = if snap.running {
        match &snap.active {
            Some(node) => format!("运行中 · {node}"),
            None => "运行中".to_string(),
        }
    } else {
        "未运行".to_string()
    };
    let _ = tray.set_tooltip(Some(format!("ProxyCtl — {status_text}")));

    if settings.tray_title {
        let title = if snap.running {
            snap.active.clone().unwrap_or_else(|| "on".into())
        } else {
            String::new()
        };
        // 菜单栏文字空间宝贵：节点名太长就截断。
        let title = if title.chars().count() > 12 {
            let mut t: String = title.chars().take(11).collect();
            t.push('…');
            t
        } else {
            title
        };
        let _ = tray.set_title(if title.is_empty() {
            None
        } else {
            Some(title.as_str())
        });
    }

    if let Some(menu) = app.try_state::<TrayMenu>() {
        let _ = menu.status.set_text(&status_text);
        let _ = menu.up.set_enabled(!snap.running);
        let _ = menu.down.set_enabled(snap.running);
        let _ = menu.restart.set_enabled(snap.running);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> PhysRect {
        PhysRect { x, y, w, h }
    }

    // 一块 1512×982 的屏幕，工作区从 y=25 开始（菜单栏 25px）。
    fn work() -> PhysRect {
        rect(0.0, 25.0, 1512.0, 957.0)
    }

    #[test]
    fn panel_drops_below_tray_icon_at_top() {
        let tray = rect(1400.0, 0.0, 24.0, 24.0);
        let (x, y) = panel_position(tray, 380.0, 560.0, work());
        assert_eq!(y, 30.0, "托盘在顶部 → 面板贴在图标下方");
        // 图标在右边，面板要往左夹住，不能出屏
        assert_eq!(x, 1512.0 - 380.0 - 4.0);
    }

    #[test]
    fn panel_flips_above_tray_icon_at_bottom() {
        let tray = rect(700.0, 950.0, 24.0, 24.0);
        let (x, y) = panel_position(tray, 380.0, 560.0, work());
        assert_eq!(x, 700.0 + 12.0 - 190.0, "水平居中于图标");
        assert_eq!(y, 950.0 - 560.0 - 6.0, "托盘在底部 → 面板往上弹");
    }

    #[test]
    fn panel_is_clamped_into_work_area() {
        // 屏幕很小、面板很大：只能贴在左上角，不能出现负坐标
        let (x, y) = panel_position(
            rect(0.0, 0.0, 24.0, 24.0),
            380.0,
            560.0,
            rect(0.0, 25.0, 300.0, 400.0),
        );
        assert_eq!(x, 4.0);
        assert_eq!(y, 29.0);
    }

    #[test]
    fn physical_and_logical_rects_agree_after_scaling() {
        let physical = tauri::Rect {
            position: tauri::Position::Physical(tauri::PhysicalPosition::new(100, 50)),
            size: tauri::Size::Physical(tauri::PhysicalSize::new(24, 24)),
        };
        assert_eq!(
            rect_to_physical(&physical, 2.0),
            rect(100.0, 50.0, 24.0, 24.0)
        );

        let logical = tauri::Rect {
            position: tauri::Position::Logical(tauri::LogicalPosition::new(50.0, 25.0)),
            size: tauri::Size::Logical(tauri::LogicalSize::new(12.0, 12.0)),
        };
        assert_eq!(
            rect_to_physical(&logical, 2.0),
            rect(100.0, 50.0, 24.0, 24.0)
        );
    }

    #[test]
    fn tray_icon_bytes_are_embedded() {
        // include_bytes! 打进去的图必须能被解码，否则打包后托盘是空的。
        let img = tray_image().expect("tray@2x.png 应该能解码");
        assert!(img.width() > 0 && img.height() > 0);
    }
}
