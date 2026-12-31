use protocol::{
    constant_time_eq, read_handshake_request, write_handshake_status, Channel, HandshakeStatus,
    RelayTelemetry,
};
use serde::Deserialize;
use std::env;
use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::time::timeout;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_DRIVER_ZIP_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub listen: String,
    pub token: String,
    pub printer_ip: String,
    pub print_port: u16,
    pub http_port: u16,
    pub ipp_port: u16,
    pub bind_source_ip: Option<String>,
    pub connect_timeout_ms: u64,
    /// Optional path to hosted Windows driver zip (streamed on demand over PCR1 channel 0x05).
    pub windows_driver_zip: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:19199".to_string(),
            token: String::new(),
            printer_ip: "192.168.0.221".to_string(),
            print_port: 9100,
            http_port: 80,
            ipp_port: 631,
            bind_source_ip: None,
            connect_timeout_ms: 5000,
            windows_driver_zip: None,
        }
    }
}

impl ServerConfig {
    fn load() -> Result<Self, String> {
        let mut config_path: Option<PathBuf> = env::var("RELAY_CONFIG").ok().map(PathBuf::from);
        let args: Vec<String> = env::args().skip(1).collect();

        let mut i = 0;
        while i < args.len() {
            if (args[i] == "-c" || args[i] == "--config") && i + 1 < args.len() {
                config_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
                continue;
            }
            if args[i] == "-h" || args[i] == "--help" {
                print_usage();
                std::process::exit(0);
            }
            i += 1;
        }

        let mut cfg = if let Some(path) = config_path {
            let raw = fs::read_to_string(&path)
                .map_err(|e| format!("无法读取配置文件 {}: {}", path.display(), e))?;
            toml::from_str::<ServerConfig>(&raw)
                .map_err(|e| format!("配置文件解析失败 {}: {}", path.display(), e))?
        } else {
            ServerConfig::default()
        };

        // Environment variable overrides
        if let Ok(v) = env::var("RELAY_LISTEN") {
            if !v.trim().is_empty() {
                cfg.listen = v.trim().to_string();
            }
        }
        if let Ok(v) = env::var("RELAY_TOKEN") {
            if !v.trim().is_empty() {
                cfg.token = v.trim().to_string();
            }
        }
        if let Ok(v) = env::var("PRINTER_IP") {
            if !v.trim().is_empty() {
                cfg.printer_ip = v.trim().to_string();
            }
        }
        if let Ok(v) = env::var("PRINTER_PRINT_PORT") {
            if let Ok(p) = v.trim().parse::<u16>() {
                cfg.print_port = p;
            }
        }
        if let Ok(v) = env::var("PRINTER_HTTP_PORT") {
            if let Ok(p) = v.trim().parse::<u16>() {
                cfg.http_port = p;
            }
        }
        if let Ok(v) = env::var("PRINTER_IPP_PORT") {
            if let Ok(p) = v.trim().parse::<u16>() {
                cfg.ipp_port = p;
            }
        }
        if let Ok(v) = env::var("BIND_SOURCE_IP") {
            let trimmed = v.trim();
            cfg.bind_source_ip = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(v) = env::var("CONNECT_TIMEOUT_MS") {
            if let Ok(ms) = v.trim().parse::<u64>() {
                cfg.connect_timeout_ms = ms.max(500);
            }
        }
        if let Ok(v) = env::var("WINDOWS_DRIVER_ZIP") {
            let trimmed = v.trim();
            cfg.windows_driver_zip = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }

        // CLI flag overrides
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "-c" | "--config" => {
                    i += 2;
                }
                "--listen" if i + 1 < args.len() => {
                    cfg.listen = args[i + 1].clone();
                    i += 2;
                }
                "--token" if i + 1 < args.len() => {
                    cfg.token = args[i + 1].clone();
                    i += 2;
                }
                "--printer-ip" if i + 1 < args.len() => {
                    cfg.printer_ip = args[i + 1].clone();
                    i += 2;
                }
                "--print-port" if i + 1 < args.len() => {
                    cfg.print_port = args[i + 1]
                        .parse()
                        .map_err(|_| "无效的 --print-port 端口号".to_string())?;
                    i += 2;
                }
                "--http-port" if i + 1 < args.len() => {
                    cfg.http_port = args[i + 1]
                        .parse()
                        .map_err(|_| "无效的 --http-port 端口号".to_string())?;
                    i += 2;
                }
                "--ipp-port" if i + 1 < args.len() => {
                    cfg.ipp_port = args[i + 1]
                        .parse()
                        .map_err(|_| "无效的 --ipp-port 端口号".to_string())?;
                    i += 2;
                }
                "--bind-source-ip" if i + 1 < args.len() => {
                    let v = args[i + 1].trim();
                    cfg.bind_source_ip = if v.is_empty() {
                        None
                    } else {
                        Some(v.to_string())
                    };
                    i += 2;
                }
                "--windows-driver-zip" if i + 1 < args.len() => {
                    let v = args[i + 1].trim();
                    cfg.windows_driver_zip = if v.is_empty() {
                        None
                    } else {
                        Some(v.to_string())
                    };
                    i += 2;
                }
                other => {
                    return Err(format!("未知参数: {other}（使用 --help 查看说明）"));
                }
            }
        }

        cfg.token = cfg.token.trim().to_string();
        if cfg.printer_ip.parse::<IpAddr>().is_err() {
            return Err(format!("无效的 PRINTER_IP: {}", cfg.printer_ip));
        }
        if let Some(ref src) = cfg.bind_source_ip {
            if src.parse::<IpAddr>().is_err() {
                return Err(format!("无效的 BIND_SOURCE_IP: {src}"));
            }
        }
        Ok(cfg)
    }
}

fn print_usage() {
    println!(
        "printer-relay-server - 极简 Linux 打印机中转守护进程 (PCR1)\n\n\
         用法:\n  printer-relay-server [选项]\n\n\
         选项:\n  \
         -c, --config <PATH>        TOML 配置文件路径 (环境变量: RELAY_CONFIG)\n  \
         --listen <ADDR:PORT>       监听地址 (默认: 0.0.0.0:19199, 环境变量: RELAY_LISTEN)\n  \
         --token <SECRET>           可选：预共享密钥 (留空为局域网免密模式, 环境变量: RELAY_TOKEN)\n  \
         --printer-ip <IP>          目标打印机 IP (默认: 192.168.0.221, 环境变量: PRINTER_IP)\n  \
         --print-port <PORT>        打印机 Raw 端口 (默认: 9100, 环境变量: PRINTER_PRINT_PORT)\n  \
         --http-port <PORT>         打印机 Web 状态端口 (默认: 80, 环境变量: PRINTER_HTTP_PORT)\n  \
         --ipp-port <PORT>          打印机 IPP/AirPrint 端口 (默认: 631, 环境变量: PRINTER_IPP_PORT)\n  \
         --bind-source-ip <IP>      可选：显式绑定的出站源 IP (方案 B, 如 192.168.0.252, 环境变量: BIND_SOURCE_IP)\n  \
         --windows-driver-zip <PATH> 可选：托管给 Windows 客户端按需拉取的原厂驱动 ZIP (环境变量: WINDOWS_DRIVER_ZIP)\n"
    );
}

struct RelayState {
    config: ServerConfig,
    printer_ip: IpAddr,
    bind_source_ip: Option<IpAddr>,
    started_at: Instant,
    active_print_sessions: AtomicU64,
    active_print_bytes: AtomicU64,
    total_print_sessions: AtomicU64,
}

impl RelayState {
    fn new(config: ServerConfig) -> Result<Self, String> {
        let printer_ip: IpAddr = config
            .printer_ip
            .parse()
            .map_err(|_| format!("invalid printer_ip: {}", config.printer_ip))?;
        let bind_source_ip = match &config.bind_source_ip {
            Some(s) => Some(
                s.parse::<IpAddr>()
                    .map_err(|_| format!("invalid bind_source_ip: {s}"))?,
            ),
            None => None,
        };
        Ok(Self {
            config,
            printer_ip,
            bind_source_ip,
            started_at: Instant::now(),
            active_print_sessions: AtomicU64::new(0),
            active_print_bytes: AtomicU64::new(0),
            total_print_sessions: AtomicU64::new(0),
        })
    }

    fn has_windows_driver(&self) -> bool {
        self.config
            .windows_driver_zip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| std::path::Path::new(p).is_file())
            .unwrap_or(false)
    }

    fn telemetry(&self) -> RelayTelemetry {
        RelayTelemetry {
            printer_ip: self.config.printer_ip.clone(),
            print_port: self.config.print_port,
            http_port: self.config.http_port,
            bind_source_ip: self.config.bind_source_ip.clone(),
            active_print_sessions: self.active_print_sessions.load(Ordering::Relaxed),
            active_print_bytes: self.active_print_bytes.load(Ordering::Relaxed),
            total_print_sessions: self.total_print_sessions.load(Ordering::Relaxed),
            uptime_secs: self.started_at.elapsed().as_secs(),
            has_windows_driver: self.has_windows_driver(),
        }
    }
}

struct PrintSessionGuard {
    state: Arc<RelayState>,
}

impl PrintSessionGuard {
    fn enter(state: Arc<RelayState>) -> Self {
        state.active_print_sessions.fetch_add(1, Ordering::Relaxed);
        state.total_print_sessions.fetch_add(1, Ordering::Relaxed);
        state.active_print_bytes.store(0, Ordering::Relaxed);
        Self { state }
    }
}

impl Drop for PrintSessionGuard {
    fn drop(&mut self) {
        let prev = self
            .state
            .active_print_sessions
            .fetch_sub(1, Ordering::Relaxed);
        if prev <= 1 {
            self.state.active_print_bytes.store(0, Ordering::Relaxed);
        }
    }
}

async fn connect_upstream(
    target: SocketAddr,
    bind_source: Option<IpAddr>,
    connect_timeout: Duration,
) -> io::Result<TcpStream> {
    let sock = match target {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    if let Some(src_ip) = bind_source {
        sock.bind(SocketAddr::new(src_ip, 0))?;
    }
    let stream = timeout(connect_timeout, sock.connect(target))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "upstream connect timed out"))??;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

async fn handle_client(mut client: TcpStream, peer: SocketAddr, state: Arc<RelayState>) {
    let _ = client.set_nodelay(true);

    let req = match timeout(HANDSHAKE_TIMEOUT, read_handshake_request(&mut client)).await {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            eprintln!("[warn] {peer} bad handshake: {err}");
            let _ = write_handshake_status(&mut client, HandshakeStatus::BadRequest).await;
            return;
        }
        Err(_) => {
            eprintln!("[warn] {peer} handshake timed out");
            return;
        }
    };

    if !state.config.token.is_empty()
        && !constant_time_eq(req.token.as_bytes(), state.config.token.as_bytes())
    {
        eprintln!("[warn] {peer} unauthorized token");
        let _ = write_handshake_status(&mut client, HandshakeStatus::Unauthorized).await;
        return;
    }

    match req.channel {
        Channel::Ping => {
            let _ = write_handshake_status(&mut client, HandshakeStatus::Ok).await;
        }
        Channel::RelayInfo => {
            if write_handshake_status(&mut client, HandshakeStatus::Ok)
                .await
                .is_err()
            {
                return;
            }
            if let Ok(payload) = serde_json::to_vec(&state.telemetry()) {
                let len = (payload.len() as u32).to_be_bytes();
                let _ = client.write_all(&len).await;
                let _ = client.write_all(&payload).await;
                let _ = client.flush().await;
            }
        }
        Channel::Print => {
            let target = SocketAddr::new(state.printer_ip, state.config.print_port);
            let connect_timeout = Duration::from_millis(state.config.connect_timeout_ms);
            let upstream = match connect_upstream(target, state.bind_source_ip, connect_timeout).await
            {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("[error] {peer} failed to connect print upstream {target}: {err}");
                    let _ =
                        write_handshake_status(&mut client, HandshakeStatus::UpstreamUnreachable)
                            .await;
                    return;
                }
            };

            if write_handshake_status(&mut client, HandshakeStatus::Ok)
                .await
                .is_err()
            {
                return;
            }

            let _guard = PrintSessionGuard::enter(state.clone());
            eprintln!("[info] {peer} -> print session started ({target})");
            let sent = proxy_with_byte_counter(client, upstream, Some(&state.active_print_bytes)).await;
            eprintln!("[info] {peer} -> print session finished ({sent} bytes forwarded)");
        }
        Channel::Http => {
            let target = SocketAddr::new(state.printer_ip, state.config.http_port);
            let connect_timeout = Duration::from_millis(state.config.connect_timeout_ms);
            let upstream = match connect_upstream(target, state.bind_source_ip, connect_timeout).await
            {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("[error] {peer} failed to connect http upstream {target}: {err}");
                    let _ =
                        write_handshake_status(&mut client, HandshakeStatus::UpstreamUnreachable)
                            .await;
                    return;
                }
            };

            if write_handshake_status(&mut client, HandshakeStatus::Ok)
                .await
                .is_err()
            {
                return;
            }

            let _ = proxy_with_byte_counter(client, upstream, None).await;
        }
        Channel::WindowsDriver => {
            let Some(path) = state
                .config
                .windows_driver_zip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                let _ = write_handshake_status(&mut client, HandshakeStatus::NotFound).await;
                return;
            };

            let mut file = match tokio::fs::File::open(path).await {
                Ok(f) => f,
                Err(err) => {
                    eprintln!("[warn] {peer} windows driver zip unavailable ({path}): {err}");
                    let _ = write_handshake_status(&mut client, HandshakeStatus::NotFound).await;
                    return;
                }
            };

            let file_len = match file.metadata().await {
                Ok(meta) if meta.is_file() && meta.len() > 0 && meta.len() <= MAX_DRIVER_ZIP_BYTES => {
                    meta.len()
                }
                _ => {
                    let _ = write_handshake_status(&mut client, HandshakeStatus::NotFound).await;
                    return;
                }
            };

            if write_handshake_status(&mut client, HandshakeStatus::Ok)
                .await
                .is_err()
            {
                return;
            }
            if client.write_all(&file_len.to_be_bytes()).await.is_err() {
                return;
            }
            match tokio::io::copy(&mut file, &mut client).await {
                Ok(sent) => {
                    let _ = client.flush().await;
                    let _ = client.shutdown().await;
                    eprintln!("[info] {peer} <- streamed windows driver zip ({sent} bytes)");
                }
                Err(err) => {
                    eprintln!("[warn] {peer} driver stream interrupted: {err}");
                }
            }
        }
        Channel::Ipp => {
            let target = SocketAddr::new(state.printer_ip, state.config.ipp_port);
            let connect_timeout = Duration::from_millis(state.config.connect_timeout_ms);
            let upstream = match connect_upstream(target, state.bind_source_ip, connect_timeout).await
            {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("[error] {peer} failed to connect ipp upstream {target}: {err}");
                    let _ =
                        write_handshake_status(&mut client, HandshakeStatus::UpstreamUnreachable)
                            .await;
                    return;
                }
            };

            if write_handshake_status(&mut client, HandshakeStatus::Ok)
                .await
                .is_err()
            {
                return;
            }

            let _ = proxy_with_byte_counter(client, upstream, None).await;
        }
    }
}

/// Half-close-aware bidirectional TCP proxy so printers receive EOF (FIN) cleanly to eject pages.
async fn proxy_with_byte_counter(
    client: TcpStream,
    upstream: TcpStream,
    counter: Option<&AtomicU64>,
) -> u64 {
    let (mut cr, mut cw) = client.into_split();
    let (mut ur, mut uw) = upstream.into_split();

    let c2u = async {
        let mut total = 0u64;
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match cr.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if uw.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                    total += n as u64;
                    if let Some(c) = counter {
                        c.fetch_add(n as u64, Ordering::Relaxed);
                    }
                }
                Err(_) => break,
            }
        }
        let _ = uw.shutdown().await;
        total
    };

    let u2c = async {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match ur.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if cw.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = cw.shutdown().await;
    };

    let (sent, _) = tokio::join!(c2u, u2c);
    sent
}

pub async fn run_server(listener: TcpListener, config: ServerConfig) -> Result<(), String> {
    let state = Arc::new(RelayState::new(config)?);
    let local_addr = listener.local_addr().map_err(|e| e.to_string())?;
    eprintln!(
        "[printer-relay-server] listening on {} -> printer {}:{} (http :{}, ipp :{}, bind_src={:?}, auth={}, win_driver={})",
        local_addr,
        state.config.printer_ip,
        state.config.print_port,
        state.config.http_port,
        state.config.ipp_port,
        state.config.bind_source_ip,
        if state.config.token.is_empty() { "open" } else { "token" },
        state.has_windows_driver()
    );

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, peer)) => {
                        let st = state.clone();
                        tokio::spawn(async move {
                            handle_client(stream, peer, st).await;
                        });
                    }
                    Err(err) => {
                        eprintln!("[error] accept failed: {err}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                eprintln!("[printer-relay-server] shutting down...");
                break;
            }
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let config = match ServerConfig::load() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("[fatal] {err}");
            std::process::exit(1);
        }
    };

    let listener = match TcpListener::bind(&config.listen).await {
        Ok(l) => l,
        Err(err) => {
            eprintln!("[fatal] 无法绑定监听地址 {}: {}", config.listen, err);
            std::process::exit(1);
        }
    };

    if let Err(err) = run_server(listener, config).await {
        eprintln!("[fatal] {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{read_handshake_status, write_handshake_request};

    async fn spawn_test_server(
        print_port: u16,
        http_port: u16,
        windows_driver_zip: Option<String>,
    ) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = ServerConfig {
            listen: addr.to_string(),
            token: "test-secret-token".to_string(),
            printer_ip: "127.0.0.1".to_string(),
            print_port,
            http_port,
            ipp_port: http_port,
            bind_source_ip: None,
            connect_timeout_ms: 2000,
            windows_driver_zip,
        };
        let state = Arc::new(RelayState::new(cfg).unwrap());
        tokio::spawn(async move {
            loop {
                if let Ok((stream, peer)) = listener.accept().await {
                    let st = state.clone();
                    tokio::spawn(handle_client(stream, peer, st));
                }
            }
        });
        addr
    }

    #[tokio::test]
    async fn rejects_wrong_token_and_allows_ping() {
        let addr = spawn_test_server(1, 1, None).await;

        let mut bad = TcpStream::connect(addr).await.unwrap();
        write_handshake_request(&mut bad, Channel::Ping, "wrong")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut bad).await.unwrap(),
            HandshakeStatus::Unauthorized
        );

        let mut ok = TcpStream::connect(addr).await.unwrap();
        write_handshake_request(&mut ok, Channel::Ping, "test-secret-token")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut ok).await.unwrap(),
            HandshakeStatus::Ok
        );
    }

    #[tokio::test]
    async fn relays_print_and_http_and_reports_telemetry() {
        // Mock printer 9100 that echoes received payload length
        let mock_print = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let print_port = mock_print.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = mock_print.accept().await.unwrap();
            let mut data = Vec::new();
            s.read_to_end(&mut data).await.unwrap();
            let resp = format!("RECEIVED:{}", data.len());
            s.write_all(resp.as_bytes()).await.unwrap();
            let _ = s.shutdown().await;
        });

        // Mock printer 80 status page
        let mock_http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_port = mock_http.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = mock_http.accept().await.unwrap();
            let mut req = [0u8; 256];
            let _ = s.read(&mut req).await;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nBrotherOK")
                .await
                .unwrap();
            let _ = s.shutdown().await;
        });

        let relay_addr = spawn_test_server(print_port, http_port, None).await;

        // 1. Print channel
        let mut pc = TcpStream::connect(relay_addr).await.unwrap();
        write_handshake_request(&mut pc, Channel::Print, "test-secret-token")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut pc).await.unwrap(),
            HandshakeStatus::Ok
        );
        pc.write_all(b"%!PS-Adobe-3.0\nhello brother").await.unwrap();
        pc.shutdown().await.unwrap();
        let mut ack = String::new();
        pc.read_to_string(&mut ack).await.unwrap();
        assert_eq!(ack, "RECEIVED:28");

        // 2. HTTP channel
        let mut hc = TcpStream::connect(relay_addr).await.unwrap();
        write_handshake_request(&mut hc, Channel::Http, "test-secret-token")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut hc).await.unwrap(),
            HandshakeStatus::Ok
        );
        hc.write_all(b"GET /general/status.html HTTP/1.1\r\nHost: printer\r\n\r\n")
            .await
            .unwrap();
        let mut hresp = String::new();
        hc.read_to_string(&mut hresp).await.unwrap();
        assert!(hresp.ends_with("BrotherOK"));

        // 3. Telemetry channel
        let mut tc = TcpStream::connect(relay_addr).await.unwrap();
        write_handshake_request(&mut tc, Channel::RelayInfo, "test-secret-token")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut tc).await.unwrap(),
            HandshakeStatus::Ok
        );
        let mut len_b = [0u8; 4];
        tc.read_exact(&mut len_b).await.unwrap();
        let len = u32::from_be_bytes(len_b) as usize;
        let mut json_b = vec![0u8; len];
        tc.read_exact(&mut json_b).await.unwrap();
        let info: RelayTelemetry = serde_json::from_slice(&json_b).unwrap();
        assert_eq!(info.total_print_sessions, 1);
        assert_eq!(info.active_print_sessions, 0);
        assert!(!info.has_windows_driver);
    }

    #[tokio::test]
    async fn serves_windows_driver_zip_over_pcr1() {
        // 1. Without configured driver -> NotFound
        let addr_none = spawn_test_server(1, 1, None).await;
        let mut c0 = TcpStream::connect(addr_none).await.unwrap();
        write_handshake_request(&mut c0, Channel::WindowsDriver, "test-secret-token")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut c0).await.unwrap(),
            HandshakeStatus::NotFound
        );

        // 2. With temp driver zip -> streams exact length + bytes
        let tmp_path = std::env::temp_dir().join("pcr1-test-driver.zip");
        let payload = b"PK\x03\x04dummy-brother-driver-archive-payload";
        std::fs::write(&tmp_path, payload).unwrap();

        let addr_ok = spawn_test_server(1, 1, Some(tmp_path.display().to_string())).await;
        let mut c1 = TcpStream::connect(addr_ok).await.unwrap();
        write_handshake_request(&mut c1, Channel::WindowsDriver, "test-secret-token")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut c1).await.unwrap(),
            HandshakeStatus::Ok
        );
        let mut len_buf = [0u8; 8];
        c1.read_exact(&mut len_buf).await.unwrap();
        let declared_len = u64::from_be_bytes(len_buf) as usize;
        assert_eq!(declared_len, payload.len());
        let mut received = Vec::new();
        c1.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, payload);

        let _ = std::fs::remove_file(&tmp_path);
    }

    #[tokio::test]
    async fn allows_open_mode_when_server_token_empty() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = ServerConfig {
            listen: addr.to_string(),
            token: String::new(),
            printer_ip: "127.0.0.1".to_string(),
            print_port: 1,
            http_port: 1,
            ipp_port: 1,
            bind_source_ip: None,
            connect_timeout_ms: 2000,
            windows_driver_zip: None,
        };
        let state = Arc::new(RelayState::new(cfg).unwrap());
        tokio::spawn(async move {
            loop {
                if let Ok((stream, peer)) = listener.accept().await {
                    let st = state.clone();
                    tokio::spawn(handle_client(stream, peer, st));
                }
            }
        });

        let mut c_empty = TcpStream::connect(addr).await.unwrap();
        write_handshake_request(&mut c_empty, Channel::Ping, "")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut c_empty).await.unwrap(),
            HandshakeStatus::Ok
        );

        let mut c_legacy = TcpStream::connect(addr).await.unwrap();
        write_handshake_request(&mut c_legacy, Channel::Ping, "any-old-token")
            .await
            .unwrap();
        assert_eq!(
            read_handshake_status(&mut c_legacy).await.unwrap(),
            HandshakeStatus::Ok
        );
    }
}
