use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

pub const TRAY_ID: &str = "main-tray";

/// Generate an in-memory 32x32 RGBA circular printer status icon without external PNG dependencies.
pub fn make_status_icon(color_name: &str) -> Image<'static> {
    let (r, g, b): (u8, u8, u8) = match color_name {
        "green" => (34, 197, 94),   // Idle / Sleep ready
        "blue" => (22, 119, 255),   // Printing / Transferring
        "orange" => (250, 140, 22), // Scanning / Copying (occupied)
        "red" => (239, 68, 68),     // Paper jam / Out of paper / Offline
        _ => (140, 140, 140),       // Unknown
    };

    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    let cx = 15.5f32;
    let cy = 15.5f32;
    let radius = 14.0f32;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = (y * size + x) * 4;

            if dist <= radius {
                // Soft border ring
                let alpha = if dist > radius - 1.0 {
                    ((radius - dist).clamp(0.0, 1.0) * 255.0) as u8
                } else {
                    255
                };

                // Draw minimal white printer glyph inside the colored circle
                let in_top_paper = (10..=21).contains(&x) && (7..=12).contains(&y);
                let in_body = (7..=24).contains(&x) && (13..=20).contains(&y);
                let in_slot = (10..=21).contains(&x) && (17..=19).contains(&y);
                let in_bottom_paper = (11..=20).contains(&x) && (19..=24).contains(&y);

                let is_white = (in_top_paper || in_body || in_bottom_paper) && !in_slot;

                if is_white {
                    rgba[idx] = 255;
                    rgba[idx + 1] = 255;
                    rgba[idx + 2] = 255;
                    rgba[idx + 3] = alpha;
                } else {
                    rgba[idx] = r;
                    rgba[idx + 1] = g;
                    rgba[idx + 2] = b;
                    rgba[idx + 3] = alpha;
                }
            }
        }
    }

    Image::new_owned(rgba, size as u32, size as u32)
}

pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "tray_show", "打开打印面板", true, None::<&str>)?;
    let refresh_item = MenuItem::with_id(app, "tray_refresh", "立即刷新状态", true, None::<&str>)?;
    let web_item = MenuItem::with_id(app, "tray_open_web", "打开打印机原厂状态页", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "tray_quit", "退出 PrinterRelay", true, None::<&str>)?;

    let menu = Menu::with_items(app, &[&show_item, &refresh_item, &web_item, &quit_item])?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(make_status_icon("gray"))
        .tooltip("PrinterRelay · 正在检测打印机状态...")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        })
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray_show" => show_main_window(app),
            "tray_refresh" => {
                crate::trigger_immediate_poll(app);
            }
            "tray_open_web" => {
                if let Some(state) = app.try_state::<crate::AppState>() {
                    let port = state.config.read().unwrap().local_http_port;
                    let _ = crate::win_spooler::open_url_in_browser(&format!(
                        "http://127.0.0.1:{port}/general/status.html"
                    ));
                }
            }
            "tray_quit" => {
                app.exit(0);
            }
            _ => {}
        })
        .build(app)?;

    Ok(())
}

pub fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

pub fn update_tray_appearance(app: &AppHandle, color: &str, tooltip: &str) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(make_status_icon(color)));
        let _ = tray.set_tooltip(Some(tooltip));
    }
}
