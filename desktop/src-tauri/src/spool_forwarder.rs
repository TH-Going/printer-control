use crate::config::{AppConfig, LocalHistoryItem};
use crate::status_poller::open_relay_channel;
use crate::win_spooler;
use protocol::Channel;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Notify};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ActiveTransferInfo {
    pub active: bool,
    pub document_name: String,
    pub bytes_sent: u64,
    pub rate_bps: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListenerStatus {
    pub print_listening: bool,
    pub print_port: u16,
    pub print_error: Option<String>,
    pub http_listening: bool,
    pub http_port: u16,
    pub http_error: Option<String>,
}

pub struct ForwarderRuntime {
    config: Arc<RwLock<AppConfig>>,
    history: Arc<Mutex<Vec<LocalHistoryItem>>>,
    print_listening: AtomicBool,
    print_error: Mutex<Option<String>>,
    http_listening: AtomicBool,
    http_error: Mutex<Option<String>>,
    active_transfer: AtomicBool,
    active_doc_name: Mutex<String>,
    active_bytes: AtomicU64,
    active_started: Mutex<Option<Instant>>,
    abort_notify: Notify,
    stop_tx: Mutex<Option<watch::Sender<bool>>>,
}

impl ForwarderRuntime {
    pub fn new(
        config: Arc<RwLock<AppConfig>>,
        history: Arc<Mutex<Vec<LocalHistoryItem>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            history,
            print_listening: AtomicBool::new(false),
            print_error: Mutex::new(None),
            http_listening: AtomicBool::new(false),
            http_error: Mutex::new(None),
            active_transfer: AtomicBool::new(false),
            active_doc_name: Mutex::new(String::new()),
            active_bytes: AtomicU64::new(0),
            active_started: Mutex::new(None),
            abort_notify: Notify::new(),
            stop_tx: Mutex::new(None),
        })
    }

    pub fn listener_status(&self) -> ListenerStatus {
        let cfg = self.config.read().unwrap().clone();
        ListenerStatus {
            print_listening: self.print_listening.load(Ordering::Relaxed),
            print_port: cfg.local_print_port,
            print_error: self.print_error.lock().unwrap().clone(),
            http_listening: self.http_listening.load(Ordering::Relaxed),
            http_port: cfg.local_http_port,
            http_error: self.http_error.lock().unwrap().clone(),
        }
    }

    pub fn active_transfer_info(&self) -> ActiveTransferInfo {
        if !self.active_transfer.load(Ordering::Relaxed) {
            return ActiveTransferInfo::default();
        }
        let bytes = self.active_bytes.load(Ordering::Relaxed);
        let elapsed_ms = self
            .active_started
            .lock()
            .unwrap()
            .map(|t| t.elapsed().as_millis() as u64)
            .unwrap_or(0);
        let rate_bps = if elapsed_ms > 100 {
            (bytes.saturating_mul(1000)) / elapsed_ms
        } else {
            bytes
        };
        ActiveTransferInfo {
            active: true,
            document_name: self.active_doc_name.lock().unwrap().clone(),
            bytes_sent: bytes,
            rate_bps,
            elapsed_ms,
        }
    }

    pub fn abort_active_transfer(&self) -> bool {
        if self.active_transfer.load(Ordering::Relaxed) {
            self.abort_notify.notify_waiters();
            true
        } else {
            false
        }
    }

    /// Start or hot-restart local 127.0.0.1 listeners (Raw 19100, HTTP 18080, IPP 19631) according to current config.
    pub fn restart(self: &Arc<Self>) {
        // Stop any previous listener loops first
        if let Some(prev) = self.stop_tx.lock().unwrap().take() {
            let _ = prev.send(true);
        }
        let (tx, rx) = watch::channel(false);
        *self.stop_tx.lock().unwrap() = Some(tx);

        let rt_print = self.clone();
        let rx_print = rx.clone();
        tauri::async_runtime::spawn(async move {
            rt_print.run_print_listener(rx_print).await;
        });

        let rt_http = self.clone();
        let rx_http = rx.clone();
        tauri::async_runtime::spawn(async move {
            rt_http.run_http_listener(rx_http).await;
        });

        let rt_ipp = self.clone();
        let rx_ipp = rx;
        tauri::async_runtime::spawn(async move {
            rt_ipp.run_ipp_listener(rx_ipp).await;
        });
    }

    async fn run_print_listener(self: Arc<Self>, mut stop_rx: watch::Receiver<bool>) {
        let port = self.config.read().unwrap().local_print_port;
        let bind_addr = format!("127.0.0.1:{port}");
        let listener = match TcpListener::bind(&bind_addr).await {
            Ok(l) => {
                self.print_listening.store(true, Ordering::Relaxed);
                *self.print_error.lock().unwrap() = None;
                l
            }
            Err(err) => {
                self.print_listening.store(false, Ordering::Relaxed);
                *self.print_error.lock().unwrap() =
                    Some(format!("无法监听 {bind_addr}: {err}"));
                return;
            }
        };

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _)) => {
                            let this = self.clone();
                            tauri::async_runtime::spawn(async move {
                                this.handle_print_stream(stream).await;
                            });
                        }
                        Err(_) => {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
        self.print_listening.store(false, Ordering::Relaxed);
    }

    async fn handle_print_stream(self: Arc<Self>, local: TcpStream) {
        let cfg = self.config.read().unwrap().clone();
        let _ = local.set_nodelay(true);

        // Try to grab the active document title from Windows Spooler for readable history
        let doc_name = if !cfg.printer_name.is_empty() {
            let pname = cfg.printer_name.clone();
            tokio::task::spawn_blocking(move || {
                let q = win_spooler::get_queue_snapshot(&pname);
                q.jobs
                    .iter()
                    .find(|j| j.is_printing)
                    .or_else(|| q.jobs.first())
                    .map(|j| j.document_name.clone())
            })
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "Windows 打印任务".to_string())
        } else {
            "本地打印流 (19100)".to_string()
        };

        let started = Instant::now();
        self.active_transfer.store(true, Ordering::Relaxed);
        self.active_bytes.store(0, Ordering::Relaxed);
        *self.active_doc_name.lock().unwrap() = doc_name.clone();
        *self.active_started.lock().unwrap() = Some(started);

        let remote = match open_relay_channel(&cfg, Channel::Print).await {
            Ok(s) => s,
            Err(err) => {
                self.finish_transfer(
                    doc_name,
                    cfg.printer_name,
                    0,
                    started.elapsed().as_millis() as u64,
                    "failed",
                    Some(err),
                );
                return;
            }
        };

        let (mut lr, mut lw) = local.into_split();
        let (mut rr, mut rw) = remote.into_split();

        let bytes_counter = &self.active_bytes;
        let l2r = async {
            let mut total = 0u64;
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match lr.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if rw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                        total += n as u64;
                        bytes_counter.store(total, Ordering::Relaxed);
                    }
                    Err(_) => break,
                }
            }
            let _ = rw.shutdown().await;
            total
        };

        let r2l = async {
            let mut buf = vec![0u8; 8 * 1024];
            loop {
                match rr.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if lw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = lw.shutdown().await;
        };

        let aborted = tokio::select! {
            _ = async { tokio::join!(l2r, r2l) } => false,
            _ = self.abort_notify.notified() => true,
        };

        let final_bytes = self.active_bytes.load(Ordering::Relaxed);
        let duration_ms = started.elapsed().as_millis() as u64;

        if aborted {
            self.finish_transfer(
                doc_name,
                cfg.printer_name,
                final_bytes,
                duration_ms,
                "aborted",
                Some("用户主动紧急中止传输".to_string()),
            );
        } else {
            self.finish_transfer(
                doc_name,
                cfg.printer_name,
                final_bytes,
                duration_ms,
                "completed",
                None,
            );
        }
    }

    fn finish_transfer(
        &self,
        document_name: String,
        printer_name: String,
        bytes_sent: u64,
        duration_ms: u64,
        status: &str,
        error_message: Option<String>,
    ) {
        self.active_transfer.store(false, Ordering::Relaxed);
        *self.active_started.lock().unwrap() = None;

        // Ignore empty 0-byte diagnostic probes unless failed/aborted
        if bytes_sent == 0 && status == "completed" {
            return;
        }

        let item = LocalHistoryItem {
            id: format!("{}", chrono::Local::now().timestamp_millis()),
            document_name,
            printer_name: if printer_name.is_empty() {
                "Brother DCP-7195DW".to_string()
            } else {
                printer_name
            },
            bytes_sent,
            duration_ms,
            status: status.to_string(),
            error_message,
            finished_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        };

        let mut list = self.history.lock().unwrap();
        list.insert(0, item);
        if list.len() > 120 {
            list.truncate(120);
        }
        let _ = crate::config::save_history(&list);
    }

    async fn run_http_listener(self: Arc<Self>, mut stop_rx: watch::Receiver<bool>) {
        let port = self.config.read().unwrap().local_http_port;
        let bind_addr = format!("127.0.0.1:{port}");
        let listener = match TcpListener::bind(&bind_addr).await {
            Ok(l) => {
                self.http_listening.store(true, Ordering::Relaxed);
                *self.http_error.lock().unwrap() = None;
                l
            }
            Err(err) => {
                self.http_listening.store(false, Ordering::Relaxed);
                *self.http_error.lock().unwrap() =
                    Some(format!("无法监听 {bind_addr}: {err}"));
                return;
            }
        };

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((mut local, _)) => {
                            let cfg = self.config.read().unwrap().clone();
                            tauri::async_runtime::spawn(async move {
                                match open_relay_channel(&cfg, Channel::Http).await {
                                    Ok(mut remote) => {
                                        let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
                                    }
                                    Err(err) => {
                                        let body = format!("Relay HTTP Proxy Error: {err}");
                                        let resp = format!(
                                            "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                            body.len(),
                                            body
                                        );
                                        let _ = local.write_all(resp.as_bytes()).await;
                                    }
                                }
                            });
                        }
                        Err(_) => {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
        self.http_listening.store(false, Ordering::Relaxed);
    }

    async fn run_ipp_listener(self: Arc<Self>, mut stop_rx: watch::Receiver<bool>) {
        let port = self.config.read().unwrap().local_ipp_port;
        if port == 0 {
            return;
        }
        let bind_addr = format!("127.0.0.1:{port}");
        let listener = match TcpListener::bind(&bind_addr).await {
            Ok(l) => l,
            Err(err) => {
                eprintln!("[warn] 无法监听本地 IPP 转发端口 {bind_addr}: {err}");
                return;
            }
        };

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((local, _)) => {
                            let this = self.clone();
                            tauri::async_runtime::spawn(async move {
                                this.handle_ipp_stream(local).await;
                            });
                        }
                        Err(_) => {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    }

    async fn handle_ipp_stream(self: Arc<Self>, mut local: TcpStream) {
        let cfg = self.config.read().unwrap().clone();
        let _ = local.set_nodelay(true);
        let started = Instant::now();

        let Ok(mut remote) = open_relay_channel(&cfg, Channel::Ipp).await else {
            let body = "Relay IPP Proxy Error";
            let resp = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = local.write_all(resp.as_bytes()).await;
            return;
        };

        if let Ok((sent, _recv)) = tokio::io::copy_bidirectional(&mut local, &mut remote).await {
            // Only log real print payloads (>16 KB) so lightweight IPP attribute polls do not clutter history
            if sent > 16 * 1024 {
                let doc_name = if !cfg.printer_name.is_empty() {
                    let pname = cfg.printer_name.clone();
                    tokio::task::spawn_blocking(move || {
                        let q = win_spooler::get_queue_snapshot(&pname);
                        q.jobs
                            .iter()
                            .find(|j| j.is_printing)
                            .or_else(|| q.jobs.first())
                            .map(|j| j.document_name.clone())
                    })
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "IPP/AirPrint 打印任务".to_string())
                } else {
                    "IPP/AirPrint 打印任务".to_string()
                };
                self.finish_transfer(
                    doc_name,
                    cfg.printer_name,
                    sent,
                    started.elapsed().as_millis() as u64,
                    "completed",
                    None,
                );
            }
        }
    }
}
