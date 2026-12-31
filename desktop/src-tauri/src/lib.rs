pub mod config;
pub mod spool_forwarder;
pub mod status_poller;
pub mod tray;
pub mod updater;
pub mod win_spooler;

use crate::config::{AppConfig, LocalHistoryItem};
use crate::spool_forwarder::{ActiveTransferInfo, ForwarderRuntime, ListenerStatus};
use crate::status_poller::{LinkDiagnostics, PrinterActivity, PrinterLiveSnapshot};
use crate::win_spooler::{QueueSnapshot, WindowsPrinterInfo};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, State, WindowEvent};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::Notify;

pub struct AppState {
    pub config: Arc<RwLock<AppConfig>>,
    pub history: Arc<Mutex<Vec<LocalHistoryItem>>>,
    pub forwarder: Arc<ForwarderRuntime>,
    pub snapshot: Arc<RwLock<PrinterLiveSnapshot>>,
    pub notify_when_idle: Arc<AtomicBool>,
    pub auto_paused_by_app: Arc<AtomicBool>,
    pub poll_trigger: Arc<Notify>,
    pub resources_dir: Arc<RwLock<Option<std::path::PathBuf>>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardPayload {
    pub config: AppConfig,
    pub live: PrinterLiveSnapshot,
    pub queue: QueueSnapshot,
    pub transfer: ActiveTransferInfo,
    pub listeners: ListenerStatus,
    pub history: Vec<LocalHistoryItem>,
    pub notify_when_idle: bool,
    pub auto_paused_by_app: bool,
    pub config_file_path: String,
}

pub fn trigger_immediate_poll(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        state.poll_trigger.notify_one();
    }
}

fn spawn_background_poller(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_info_fetch: Option<Instant> = None;
        let mut prev_activity = PrinterActivity::Unknown;

        loop {
            let (cfg, cached_info, transfer_active, poll_trigger) = {
                let state = app.state::<AppState>();
                let cfg = state.config.read().unwrap().clone();
                let info = state.snapshot.read().unwrap().device_info.clone();
                let active = state.forwarder.active_transfer_info().active;
                (cfg, info, active, state.poll_trigger.clone())
            };

            let need_full_info = last_info_fetch
                .map(|t| t.elapsed() >= Duration::from_secs(45))
                .unwrap_or(true);

            let snap = status_poller::poll_printer_snapshot(&cfg, need_full_info, &cached_info).await;
            if snap.relay_connected && snap.device_info.model_name.is_some() && need_full_info {
                last_info_fetch = Some(Instant::now());
            }

            // Update tray icon & tooltip
            let tray_color = if transfer_active {
                "blue"
            } else {
                snap.activity.tray_color()
            };
            let model = snap
                .device_info
                .model_name
                .as_deref()
                .unwrap_or("网络打印机");
            let tooltip = format!("PrinterRelay · {model}\n{}", snap.display_text);
            tray::update_tray_appearance(&app, tray_color, &tooltip);

            // Handle one-shot "notify me when printer becomes idle"
            {
                let state = app.state::<AppState>();
                let want_notify = state.notify_when_idle.load(Ordering::Relaxed);
                if want_notify && snap.relay_connected && snap.activity.is_available() {
                    if prev_activity.is_busy() || prev_activity == PrinterActivity::Error || prev_activity == PrinterActivity::Unknown {
                        state.notify_when_idle.store(false, Ordering::Relaxed);
                        let _ = app
                            .notification()
                            .builder()
                            .title("打印机已空闲，可以打印")
                            .body(format!("{model} 当前状态：{}", snap.display_text))
                            .show();
                    }
                }

                // Optional auto-pause queue when someone else occupies the physical printer
                if cfg.auto_pause_when_busy && !cfg.printer_name.is_empty() && !transfer_active {
                    let pname = cfg.printer_name.clone();
                    let currently_auto_paused = state.auto_paused_by_app.load(Ordering::Relaxed);
                    if snap.relay_connected && snap.activity.is_busy() && !currently_auto_paused {
                        let p2 = pname.clone();
                        let res = tokio::task::spawn_blocking(move || {
                            win_spooler::control_printer(&p2, "pause")
                        })
                        .await
                        .ok();
                        if matches!(res, Some(Ok(()))) {
                            state.auto_paused_by_app.store(true, Ordering::Relaxed);
                        }
                    } else if snap.relay_connected && snap.activity.is_available() && currently_auto_paused {
                        let p2 = pname.clone();
                        let res = tokio::task::spawn_blocking(move || {
                            win_spooler::control_printer(&p2, "resume")
                        })
                        .await
                        .ok();
                        if matches!(res, Some(Ok(()))) {
                            state.auto_paused_by_app.store(false, Ordering::Relaxed);
                        }
                    }
                }

                *state.snapshot.write().unwrap() = snap.clone();
            }

            prev_activity = snap.activity;

            // Adaptive polling interval: 2s while transferring, user setting while visible, 15s while hidden in tray
            let visible = app
                .get_webview_window("main")
                .and_then(|w| w.is_visible().ok())
                .unwrap_or(false);
            let wait_secs = if transfer_active {
                2
            } else if visible {
                cfg.poll_interval_secs.clamp(2, 60)
            } else {
                cfg.poll_interval_secs.max(15).min(60)
            };

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                _ = poll_trigger.notified() => {}
            }
        }
    });
}

#[tauri::command]
async fn get_dashboard(state: State<'_, AppState>) -> Result<DashboardPayload, String> {
    let cfg = state.config.read().unwrap().clone();
    let live = state.snapshot.read().unwrap().clone();
    let transfer = state.forwarder.active_transfer_info();
    let listeners = state.forwarder.listener_status();
    let history = state.history.lock().unwrap().clone();
    let notify_when_idle = state.notify_when_idle.load(Ordering::Relaxed);
    let auto_paused_by_app = state.auto_paused_by_app.load(Ordering::Relaxed);

    let pname = cfg.printer_name.clone();
    let queue = tokio::task::spawn_blocking(move || win_spooler::get_queue_snapshot(&pname))
        .await
        .map_err(|e| e.to_string())?;

    Ok(DashboardPayload {
        config: cfg,
        live,
        queue,
        transfer,
        listeners,
        history,
        notify_when_idle,
        auto_paused_by_app,
        config_file_path: config::config_path().display().to_string(),
    })
}

#[tauri::command]
async fn refresh_live_status(
    app: AppHandle,
    state: State<'_, AppState>,
    full_info: bool,
) -> Result<PrinterLiveSnapshot, String> {
    let cfg = state.config.read().unwrap().clone();
    let cached_info = state.snapshot.read().unwrap().device_info.clone();
    let snap = status_poller::poll_printer_snapshot(&cfg, full_info, &cached_info).await;
    let model = snap
        .device_info
        .model_name
        .as_deref()
        .unwrap_or("网络打印机");
    let tooltip = format!("PrinterRelay · {model}\n{}", snap.display_text);
    tray::update_tray_appearance(&app, snap.activity.tray_color(), &tooltip);
    *state.snapshot.write().unwrap() = snap.clone();
    Ok(snap)
}

#[tauri::command]
async fn save_app_config(
    new_config: AppConfig,
    state: State<'_, AppState>,
) -> Result<AppConfig, String> {
    if new_config.relay_host.trim().is_empty() {
        return Err("Linux 中转器地址不能为空".to_string());
    }
    let old = state.config.read().unwrap().clone();
    config::save_config(&new_config)?;
    *state.config.write().unwrap() = new_config.clone();

    if old.local_print_port != new_config.local_print_port
        || old.local_http_port != new_config.local_http_port
        || old.local_ipp_port != new_config.local_ipp_port
    {
        state.forwarder.restart();
    }
    state.poll_trigger.notify_one();
    Ok(new_config)
}

#[tauri::command]
async fn set_notify_when_idle(
    enabled: bool,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    state.notify_when_idle.store(enabled, Ordering::Relaxed);
    if enabled {
        state.poll_trigger.notify_one();
    }
    Ok(enabled)
}

#[tauri::command]
async fn list_windows_printers(
    state: State<'_, AppState>,
) -> Result<Vec<WindowsPrinterInfo>, String> {
    let port = state.config.read().unwrap().local_print_port;
    tokio::task::spawn_blocking(move || win_spooler::list_printers(port))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_windows_drivers() -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(win_spooler::list_installed_drivers)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn control_print_job(
    job_id: u32,
    action: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let pname = state.config.read().unwrap().printer_name.clone();
    if pname.trim().is_empty() {
        return Err("尚未绑定 Windows 打印机".to_string());
    }
    // If cancelling a job while a live stream is pumping, also abort the active relay TCP stream
    if action == "cancel" || action == "delete" {
        let _ = state.forwarder.abort_active_transfer();
    }
    tokio::task::spawn_blocking(move || win_spooler::control_job(&pname, job_id, &action))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn control_printer_queue(
    action: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let pname = state.config.read().unwrap().printer_name.clone();
    if pname.trim().is_empty() {
        return Err("尚未绑定 Windows 打印机".to_string());
    }
    if action == "purge" {
        let _ = state.forwarder.abort_active_transfer();
    }
    if action == "resume" {
        state.auto_paused_by_app.store(false, Ordering::Relaxed);
    }
    tokio::task::spawn_blocking(move || win_spooler::control_printer(&pname, &action))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn abort_active_transfer(state: State<'_, AppState>) -> bool {
    state.forwarder.abort_active_transfer()
}

#[tauri::command]
async fn run_diagnostics(state: State<'_, AppState>) -> Result<LinkDiagnostics, String> {
    let cfg = state.config.read().unwrap().clone();
    let ls = state.forwarder.listener_status();
    Ok(status_poller::run_link_diagnostics(&cfg, ls.print_listening, ls.http_listening).await)
}

#[tauri::command]
async fn one_click_setup_printer(
    printer_name: Option<String>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let (cfg_snapshot, target_name, res_dir) = {
        let cfg = state.config.read().unwrap().clone();
        let target = printer_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if cfg.printer_name.trim().is_empty() {
                    config::DEFAULT_PRINTER_NAME.to_string()
                } else {
                    cfg.printer_name.clone()
                }
            });
        let res = state.resources_dir.read().unwrap().clone();
        (cfg, target, res)
    };

    // On Windows, if Brother official driver is not yet installed locally, pull signed driver zip from Linux relay on demand
    let driver_zip: Option<std::path::PathBuf> = {
        #[cfg(windows)]
        {
            let already_installed = tokio::task::spawn_blocking(|| {
                win_spooler::list_installed_drivers()
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case("Brother DCP-7195DW Printer"))
            })
            .await
            .unwrap_or(false);

            if already_installed {
                None
            } else {
                match Box::pin(win_spooler::fetch_windows_driver_zip(&cfg_snapshot)).await {
                    Ok(path) => path,
                    Err(err) => {
                        eprintln!("[warn] fetch windows driver from Linux relay failed, falling back: {err}");
                        None
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            None
        }
    };

    let port = cfg_snapshot.local_print_port;
    let ipp_port = cfg_snapshot.local_ipp_port;
    let target_clone = target_name.clone();
    let msg = tokio::task::spawn_blocking(move || {
        win_spooler::one_click_auto_setup(
            port,
            ipp_port,
            &target_clone,
            res_dir.as_deref(),
            driver_zip.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())??;

    {
        let mut cfg = state.config.write().unwrap();
        cfg.printer_name = target_name;
        let _ = config::save_config(&cfg);
    }
    state.poll_trigger.notify_one();
    Ok(msg)
}

#[tauri::command]
async fn setup_relay_port(
    printer_name: Option<String>,
    driver_name: Option<String>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let port = state.config.read().unwrap().local_print_port;
    let pname_clone = printer_name.clone();
    let port_name = tokio::task::spawn_blocking(move || {
        win_spooler::setup_local_tcp_port(port, pname_clone.as_deref(), driver_name.as_deref())
    })
    .await
    .map_err(|e| e.to_string())??;

    // If user created a printer with a name, auto-bind it in config
    if let Some(pname) = printer_name {
        if !pname.trim().is_empty() {
            let mut cfg = state.config.write().unwrap();
            cfg.printer_name = pname.trim().to_string();
            let _ = config::save_config(&cfg);
        }
    }
    Ok(port_name)
}

#[tauri::command]
fn open_printer_web_page(state: State<'_, AppState>) -> Result<(), String> {
    let port = state.config.read().unwrap().local_http_port;
    win_spooler::open_url_in_browser(&format!("http://127.0.0.1:{port}/general/status.html"))
}

#[tauri::command]
fn open_system_queue(state: State<'_, AppState>) -> Result<(), String> {
    let pname = state.config.read().unwrap().printer_name.clone();
    win_spooler::open_windows_queue_window(&pname)
}

#[tauri::command]
fn open_add_printer_wizard() -> Result<(), String> {
    win_spooler::open_add_printer_wizard()
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("仅允许打开 HTTP/HTTPS 链接".to_string());
    }
    win_spooler::open_url_in_browser(&url)
}

#[tauri::command]
fn get_app_version() -> String {
    updater::CURRENT_VERSION.to_string()
}

#[tauri::command]
async fn check_for_update() -> Result<updater::UpdateCheckResult, String> {
    Box::pin(updater::check_github_release()).await
}

#[tauri::command]
async fn install_github_update(
    app: AppHandle,
    download_url: String,
    asset_name: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let proxy = state.config.read().unwrap().github_proxy.clone();
    Box::pin(updater::download_and_launch_update(&app, &download_url, &asset_name, &proxy)).await
}

#[tauri::command]
fn clear_local_history(state: State<'_, AppState>) -> Result<(), String> {
    let mut list = state.history.lock().unwrap();
    list.clear();
    config::save_history(&list)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let initial_res_dir = config::resolve_resources_dir(None);
    let mut initial_cfg = config::load_config_with_resources(initial_res_dir.as_deref());
    // Auto-select any existing Windows printer bound to our local relay port if configured one is missing
    if let Ok(printers) = win_spooler::list_printers(initial_cfg.local_print_port) {
        let exists = printers.iter().any(|p| p.name == initial_cfg.printer_name);
        if !exists {
            if let Some(found) = printers.into_iter().find(|p| p.is_relay_port) {
                initial_cfg.printer_name = found.name;
                let _ = config::save_config(&initial_cfg);
            }
        }
    }

    let cfg_arc = Arc::new(RwLock::new(initial_cfg));
    let history_arc = Arc::new(Mutex::new(config::load_history()));
    let forwarder = ForwarderRuntime::new(cfg_arc.clone(), history_arc.clone());
    let resources_dir_arc = Arc::new(RwLock::new(initial_res_dir));

    let app_state = AppState {
        config: cfg_arc.clone(),
        history: history_arc,
        forwarder: forwarder.clone(),
        snapshot: Arc::new(RwLock::new(PrinterLiveSnapshot::default())),
        notify_when_idle: Arc::new(AtomicBool::new(false)),
        auto_paused_by_app: Arc::new(AtomicBool::new(false)),
        poll_trigger: Arc::new(Notify::new()),
        resources_dir: resources_dir_arc.clone(),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .manage(app_state)
        .setup(move |app| {
            // Re-resolve resource_dir using Tauri's official path resolver (covers installed NSIS bundle)
            if let Ok(tauri_res) = app.path().resource_dir() {
                if let Some(resolved) = config::resolve_resources_dir(Some(&tauri_res)) {
                    *resources_dir_arc.write().unwrap() = Some(resolved.clone());
                    // Re-seed config if token was still empty before Tauri resolved resource_dir
                    let refreshed = config::load_config_with_resources(Some(&resolved));
                    *cfg_arc.write().unwrap() = refreshed;
                }
            }
            tray::setup_tray(app.handle())?;
            forwarder.restart();
            spawn_background_poller(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let minimize = window
                    .app_handle()
                    .state::<AppState>()
                    .config
                    .read()
                    .unwrap()
                    .minimize_to_tray;
                if minimize {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_dashboard,
            refresh_live_status,
            save_app_config,
            set_notify_when_idle,
            list_windows_printers,
            list_windows_drivers,
            control_print_job,
            control_printer_queue,
            abort_active_transfer,
            run_diagnostics,
            one_click_setup_printer,
            setup_relay_port,
            open_printer_web_page,
            open_system_queue,
            open_add_printer_wizard,
            open_external_url,
            get_app_version,
            check_for_update,
            install_github_update,
            clear_local_history,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PrinterRelay desktop application");
}
