use crate::config::AppConfig;
use protocol::{
    read_handshake_status, write_handshake_request, Channel, HandshakeStatus, RelayTelemetry,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const IO_TIMEOUT: Duration = Duration::from_secs(4);

/// Normalized real-time printer activity state.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PrinterActivity {
    Idle,
    Sleep,
    ReadyWarning,
    Printing,
    Scanning,
    Copying,
    Canceling,
    Warming,
    Error,
    Offline,
    Unknown,
}

impl PrinterActivity {
    /// Whether the physical printer is currently occupied by an active job (print/scan/copy/cancel/warming).
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            Self::Printing | Self::Scanning | Self::Copying | Self::Canceling | Self::Warming
        )
    }

    /// Whether the printer is ready to accept a new job without colliding with someone else.
    pub fn is_available(self) -> bool {
        matches!(self, Self::Idle | Self::Sleep | Self::ReadyWarning)
    }

    /// Tray icon color bucket: "green" | "blue" | "orange" | "red" | "gray"
    pub fn tray_color(self) -> &'static str {
        match self {
            Self::Idle | Self::Sleep | Self::ReadyWarning => "green",
            Self::Printing | Self::Warming => "blue",
            Self::Scanning | Self::Copying | Self::Canceling => "orange",
            Self::Error | Self::Offline => "red",
            Self::Unknown => "gray",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PrinterDeviceInfo {
    pub model_name: Option<String>,
    pub serial_number: Option<String>,
    pub toner_percent: Option<u8>,
    pub drum_percent: Option<u8>,
    pub total_pages: Option<u64>,
    pub print_pages: Option<u64>,
    pub copy_pages: Option<u64>,
    pub scan_pages: Option<u64>,
    pub jam_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrinterLiveSnapshot {
    pub relay_connected: bool,
    pub relay_latency_ms: Option<u64>,
    pub relay_error: Option<String>,
    pub relay_telemetry: Option<RelayTelemetry>,
    pub activity: PrinterActivity,
    /// Severity for UI badges: "ok" | "warning" | "busy" | "error" | "offline"
    pub severity: String,
    pub display_text: String,
    pub raw_status_text: Option<String>,
    pub raw_status_class: Option<String>,
    pub device_info: PrinterDeviceInfo,
    pub checked_at: String,
}

impl Default for PrinterLiveSnapshot {
    fn default() -> Self {
        Self {
            relay_connected: false,
            relay_latency_ms: None,
            relay_error: Some("尚未检测连接".to_string()),
            relay_telemetry: None,
            activity: PrinterActivity::Offline,
            severity: "offline".to_string(),
            display_text: "未连接 Linux 中转".to_string(),
            raw_status_text: None,
            raw_status_class: None,
            device_info: PrinterDeviceInfo::default(),
            checked_at: chrono::Local::now().format("%H:%M:%S").to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkDiagnostics {
    pub local_print_listening: bool,
    pub local_print_port: u16,
    pub local_http_listening: bool,
    pub local_http_port: u16,
    pub relay_ok: bool,
    pub relay_latency_ms: Option<u64>,
    pub relay_message: String,
    pub printer_print_ok: bool,
    pub printer_print_message: String,
    pub printer_http_ok: bool,
    pub printer_http_message: String,
}

/// Open an authenticated PCR1 channel to the Linux relay server.
pub async fn open_relay_channel(
    cfg: &AppConfig,
    channel: Channel,
) -> Result<TcpStream, String> {
    let addr = format!("{}:{}", cfg.relay_host.trim(), cfg.relay_port);
    let mut stream = timeout(IO_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| format!("连接 Linux 中转器 {addr} 超时"))?
        .map_err(|e| format!("无法连接 Linux 中转器 {addr}: {e}"))?;

    let _ = stream.set_nodelay(true);
    timeout(IO_TIMEOUT, write_handshake_request(&mut stream, channel, &cfg.token))
        .await
        .map_err(|_| "发送 PCR1 握手超时".to_string())?
        .map_err(|e| format!("发送 PCR1 握手失败: {e}"))?;

    let status = timeout(IO_TIMEOUT, read_handshake_status(&mut stream))
        .await
        .map_err(|_| "等待 Linux 中转响应超时".to_string())?
        .map_err(|e| format!("读取 Linux 中转响应失败: {e}"))?;

    if status != HandshakeStatus::Ok {
        return Err(status.message().to_string());
    }
    Ok(stream)
}

async fn fetch_relay_telemetry(cfg: &AppConfig) -> Result<(RelayTelemetry, u64), String> {
    let t0 = Instant::now();
    let mut stream = open_relay_channel(cfg, Channel::RelayInfo).await?;
    let mut len_b = [0u8; 4];
    timeout(IO_TIMEOUT, stream.read_exact(&mut len_b))
        .await
        .map_err(|_| "读取中转状态超时".to_string())?
        .map_err(|e| format!("读取中转状态失败: {e}"))?;
    let len = u32::from_be_bytes(len_b) as usize;
    if len > 65536 {
        return Err("中转状态响应过大".to_string());
    }
    let mut buf = vec![0u8; len];
    timeout(IO_TIMEOUT, stream.read_exact(&mut buf))
        .await
        .map_err(|_| "读取中转数据超时".to_string())?
        .map_err(|e| format!("读取中转数据失败: {e}"))?;
    let latency = t0.elapsed().as_millis() as u64;
    let info: RelayTelemetry =
        serde_json::from_slice(&buf).map_err(|e| format!("解析中转状态失败: {e}"))?;
    Ok((info, latency))
}

async fn fetch_printer_http_page(cfg: &AppConfig, path: &str) -> Result<String, String> {
    let mut stream = open_relay_channel(cfg, Channel::Http).await?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: printer\r\nUser-Agent: PrinterRelay/0.1\r\nAccept-Language: zh-CN,zh;q=0.9,en;q=0.8\r\nConnection: close\r\n\r\n"
    );
    timeout(IO_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| "请求打印机状态页超时".to_string())?
        .map_err(|e| format!("请求打印机状态页失败: {e}"))?;

    let mut raw = Vec::with_capacity(8192);
    let mut chunk = vec![0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || raw.len() >= 128 * 1024 {
            break;
        }
        match timeout(remaining, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => raw.extend_from_slice(&chunk[..n]),
            Ok(Err(_)) | Err(_) => break,
        }
    }

    let text = String::from_utf8_lossy(&raw).into_owned();
    if let Some(pos) = text.find("\r\n\r\n") {
        Ok(text[pos + 4..].to_string())
    } else if let Some(pos) = text.find("\n\n") {
        Ok(text[pos + 2..].to_string())
    } else {
        Ok(text)
    }
}

/// Parse Brother `/general/status.html` DOM:
/// `<div id="moni_data"><span class="moni moniWarning">更换硒鼓</span></div>`
pub fn parse_brother_status_html(
    html: &str,
) -> (PrinterActivity, String, String, Option<String>, Option<String>, Option<u8>) {
    static MONI_RE: OnceLock<Regex> = OnceLock::new();
    static TONER_HEIGHT_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();

    let moni_re = MONI_RE.get_or_init(|| {
        Regex::new(r#"(?is)<div[^>]*id=["']moni_data["'][^>]*>\s*<span[^>]*class=["']([^"']*)["'][^>]*>(.*?)</span>"#).unwrap()
    });
    let toner_re = TONER_HEIGHT_RE.get_or_init(|| {
        Regex::new(r#"(?is)class=["'][^"']*tonerremain[^"']*["'][^>]*height=["'](\d+)["']"#).unwrap()
    });
    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());

    let toner_from_bar = toner_re
        .captures(html)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok())
        .map(|h| ((h.min(56) * 100) / 56).min(100) as u8);

    let (raw_class, raw_text) = if let Some(cap) = moni_re.captures(html) {
        let cls = cap.get(1).map(|m| m.as_str().trim().to_string());
        let txt = cap.get(2).map(|m| {
            let stripped = tag_re.replace_all(m.as_str(), " ");
            stripped
                .replace("&nbsp;", " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
        (cls, txt)
    } else {
        (None, None)
    };

    let Some(text) = raw_text.clone().filter(|t| !t.is_empty()) else {
        return (
            PrinterActivity::Unknown,
            "warning".to_string(),
            "已连接，未能解析状态文字".to_string(),
            raw_text,
            raw_class,
            toner_from_bar,
        );
    };

    let lower = text.to_lowercase();
    let cls_lower = raw_class.as_deref().unwrap_or("").to_lowercase();

    let (activity, severity, display) = if contains_any(&lower, &["扫描", "scanning", "scan"]) {
        (
            PrinterActivity::Scanning,
            "busy",
            format!("正在扫描（机器占用 · {text}）"),
        )
    } else if contains_any(&lower, &["复印", "copying", "copy"]) {
        (
            PrinterActivity::Copying,
            "busy",
            format!("正在复印（机器占用 · {text}）"),
        )
    } else if contains_any(
        &lower,
        &["取消", "canceling", "cancelling", "abort", "正在删除"],
    ) {
        (
            PrinterActivity::Canceling,
            "busy",
            format!("正在取消任务（{text}）"),
        )
    } else if contains_any(
        &lower,
        &[
            "正在打印",
            "打印中",
            "接收数据",
            "printing",
            "receiving data",
            "processing",
            "剩余数据",
        ],
    ) {
        (
            PrinterActivity::Printing,
            "busy",
            format!("正在打印（{text}）"),
        )
    } else if contains_any(&lower, &["预热", "冷却", "请稍候", "warming", "cooling", "please wait"]) {
        (
            PrinterActivity::Warming,
            "busy",
            format!("设备预热/冷却中（{text}）"),
        )
    } else if contains_any(
        &lower,
        &[
            "卡纸",
            "jam",
            "缺纸",
            "无纸",
            "no paper",
            "out of paper",
            "盖打开",
            "cover is open",
            "cover open",
            "墨粉用尽",
            "replace toner",
            "no toner",
            "无硒鼓",
            "no drum",
            "无法打印",
            "unable to print",
            "错误",
            "error",
        ],
    ) || cls_lower.contains("monierror")
        || cls_lower.contains("monierr")
    {
        (
            PrinterActivity::Error,
            "error",
            format!("设备异常停机：{text}"),
        )
    } else if contains_any(&lower, &["深度休眠", "休眠", "sleep", "deep sleep"]) {
        (
            PrinterActivity::Sleep,
            "ok",
            format!("休眠就绪（发打印自动唤醒 · {text}）"),
        )
    } else if contains_any(&lower, &["就绪", "ready", "空闲", "idle"]) {
        (PrinterActivity::Idle, "ok", format!("空闲就绪（{text}）"))
    } else if contains_any(
        &lower,
        &[
            "更换硒鼓",
            "硒鼓",
            "墨粉不足",
            "墨粉量低",
            "toner low",
            "replace drum",
            "drum end soon",
        ],
    ) || cls_lower.contains("moniwarning")
        || cls_lower.contains("moniwarn")
    {
        (
            PrinterActivity::ReadyWarning,
            "warning",
            format!("可打印 · 维护提醒：{text}"),
        )
    } else if cls_lower.contains("moniok") {
        (PrinterActivity::Idle, "ok", format!("空闲就绪（{text}）"))
    } else {
        (PrinterActivity::Unknown, "warning", format!("设备状态：{text}"))
    };

    (
        activity,
        severity.to_string(),
        display,
        raw_text,
        raw_class,
        toner_from_bar,
    )
}

/// Parse Brother `/general/information.html` `<dt>...</dt><dd>...</dd>` pairs.
pub fn parse_brother_info_html(html: &str) -> PrinterDeviceInfo {
    static DTDD_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    static NUM_RE: OnceLock<Regex> = OnceLock::new();

    let dtdd_re = DTDD_RE.get_or_init(|| {
        Regex::new(r"(?is)<dt[^>]*>(.*?)</dt>\s*<dd[^>]*>(.*?)</dd>").unwrap()
    });
    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    let num_re = NUM_RE.get_or_init(|| Regex::new(r"(\d+)").unwrap());

    let mut info = PrinterDeviceInfo::default();
    for cap in dtdd_re.captures_iter(html) {
        let k = tag_re
            .replace_all(cap.get(1).map(|m| m.as_str()).unwrap_or(""), "")
            .replace("&nbsp;", " ")
            .trim()
            .to_string();
        let v = tag_re
            .replace_all(cap.get(2).map(|m| m.as_str()).unwrap_or(""), "")
            .replace("&nbsp;", " ")
            .trim()
            .to_string();

        let parse_u64 = || {
            num_re
                .captures(&v)
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().parse::<u64>().ok())
        };

        let kl = k.to_lowercase();
        if k.contains("型号") || kl.contains("model name") {
            info.model_name = Some(v);
        } else if k.contains("序列号") || kl.contains("serial no") {
            info.serial_number = Some(v);
        } else if (k.contains("墨粉") || kl.contains("toner")) && v.contains('%') {
            if let Some(n) = parse_u64() {
                info.toner_percent = Some(n.min(100) as u8);
            }
        } else if (k.contains("硒鼓") || kl.contains("drum")) && v.contains('%') {
            if let Some(n) = parse_u64() {
                info.drum_percent = Some(n.min(100) as u8);
            }
        } else if k == "页码计数器" || kl == "page counter" {
            info.total_pages = parse_u64();
        } else if k == "打印" || kl == "print" {
            if info.print_pages.is_none() {
                info.print_pages = parse_u64();
            }
        } else if k == "复印" || kl == "copy" {
            if info.copy_pages.is_none() {
                info.copy_pages = parse_u64();
            }
        } else if k.contains("扫描页码") || kl.contains("scan") {
            if info.scan_pages.is_none() {
                info.scan_pages = parse_u64();
            }
        } else if k == "卡纸总页数" || kl.contains("total paper jams") {
            info.jam_count = parse_u64();
        }
    }
    info
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// Poll both Linux relay telemetry and Brother HTTP status pages.
pub async fn poll_printer_snapshot(
    cfg: &AppConfig,
    fetch_full_info: bool,
    cached_info: &PrinterDeviceInfo,
) -> PrinterLiveSnapshot {
    let checked_at = chrono::Local::now().format("%H:%M:%S").to_string();

    let (telemetry, latency_ms) = match fetch_relay_telemetry(cfg).await {
        Ok(res) => res,
        Err(err) => {
            return PrinterLiveSnapshot {
                relay_connected: false,
                relay_latency_ms: None,
                relay_error: Some(err.clone()),
                relay_telemetry: None,
                activity: PrinterActivity::Offline,
                severity: "offline".to_string(),
                display_text: format!("Linux 中转未连通：{err}"),
                raw_status_text: None,
                raw_status_class: None,
                device_info: cached_info.clone(),
                checked_at,
            };
        }
    };

    let mut device_info = cached_info.clone();
    if fetch_full_info || device_info.model_name.is_none() {
        if let Ok(info_html) = fetch_printer_http_page(cfg, "/general/information.html").await {
            let parsed = parse_brother_info_html(&info_html);
            if parsed.model_name.is_some() || parsed.toner_percent.is_some() {
                device_info = parsed;
            }
        }
    }

    match fetch_printer_http_page(cfg, "/general/status.html").await {
        Ok(status_html) => {
            let (mut activity, mut severity, mut display_text, raw_text, raw_class, bar_toner) =
                parse_brother_status_html(&status_html);
            if device_info.toner_percent.is_none() {
                device_info.toner_percent = bar_toner;
            }
            // If Linux relay is actively pumping a print stream right now, reflect Printing immediately
            if telemetry.active_print_sessions > 0 && activity.is_available() {
                activity = PrinterActivity::Printing;
                severity = "busy".to_string();
                display_text = format!(
                    "中转通道正在发送打印流（已发 {} KB）",
                    telemetry.active_print_bytes / 1024
                );
            }
            PrinterLiveSnapshot {
                relay_connected: true,
                relay_latency_ms: Some(latency_ms),
                relay_error: None,
                relay_telemetry: Some(telemetry),
                activity,
                severity,
                display_text,
                raw_status_text: raw_text,
                raw_status_class: raw_class,
                device_info,
                checked_at,
            }
        }
        Err(err) => PrinterLiveSnapshot {
            relay_connected: true,
            relay_latency_ms: Some(latency_ms),
            relay_error: Some(err.clone()),
            relay_telemetry: Some(telemetry),
            activity: PrinterActivity::Offline,
            severity: "error".to_string(),
            display_text: format!("Linux 已通，但打印机状态页不可达：{err}"),
            raw_status_text: None,
            raw_status_class: None,
            device_info,
            checked_at,
        },
    }
}

/// Three-stage link diagnostic for the Settings & Diagnostics panel.
pub async fn run_link_diagnostics(
    cfg: &AppConfig,
    local_print_listening: bool,
    local_http_listening: bool,
) -> LinkDiagnostics {
    let t0 = Instant::now();
    let (relay_ok, relay_latency_ms, relay_message) =
        match open_relay_channel(cfg, Channel::Ping).await {
            Ok(_) => (
                true,
                Some(t0.elapsed().as_millis() as u64),
                format!(
                    "已连通 Linux 中转器 {}:{}{}",
                    cfg.relay_host,
                    cfg.relay_port,
                    if cfg.token.trim().is_empty() {
                        ""
                    } else {
                        "，密钥校验通过"
                    }
                ),
            ),
            Err(e) => (false, None, e),
        };

    if !relay_ok {
        return LinkDiagnostics {
            local_print_listening,
            local_print_port: cfg.local_print_port,
            local_http_listening,
            local_http_port: cfg.local_http_port,
            relay_ok: false,
            relay_latency_ms: None,
            relay_message,
            printer_print_ok: false,
            printer_print_message: "需先打通 Linux 中转连接".to_string(),
            printer_http_ok: false,
            printer_http_message: "需先打通 Linux 中转连接".to_string(),
        };
    }

    let (printer_print_ok, printer_print_message) =
        match open_relay_channel(cfg, Channel::Print).await {
            Ok(s) => {
                drop(s);
                (true, "打印机 9100 Raw 打印端口畅通".to_string())
            }
            Err(e) => (false, e),
        };

    let (printer_http_ok, printer_http_message) =
        match fetch_printer_http_page(cfg, "/general/status.html").await {
            Ok(html) => {
                let (_, _, display, _, _, _) = parse_brother_status_html(&html);
                (true, format!("状态页 80 端口畅通：{display}"))
            }
            Err(e) => (false, e),
        };

    LinkDiagnostics {
        local_print_listening,
        local_print_port: cfg.local_print_port,
        local_http_listening,
        local_http_port: cfg.local_http_port,
        relay_ok,
        relay_latency_ms,
        relay_message,
        printer_print_ok,
        printer_print_message,
        printer_http_ok,
        printer_http_message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_brother_dcp7195dw_samples() {
        let status_html = r#"<dl class="items"><dt>设备状态</dt><dd><div id="moni_data"><span class="moni moniWarning">更换硒鼓</span></div></dd><dt>墨粉量</dt><dd><img src="../common/images/black.gif" alt="Black" class="tonerremain" height="50" /></dd></dl>"#;
        let (act, sev, disp, raw, cls, bar) = parse_brother_status_html(status_html);
        assert_eq!(act, PrinterActivity::ReadyWarning);
        assert_eq!(sev, "warning");
        assert!(disp.contains("更换硒鼓"));
        assert_eq!(raw.as_deref(), Some("更换硒鼓"));
        assert_eq!(cls.as_deref(), Some("moni moniWarning"));
        assert!(bar.unwrap() >= 85);

        let scan_html = r#"<div id="moni_data"><span class="moni moniOk">正在扫描</span></div>"#;
        let (act2, sev2, _, _, _, _) = parse_brother_status_html(scan_html);
        assert_eq!(act2, PrinterActivity::Scanning);
        assert_eq!(sev2, "busy");

        let info_html = r#"<dt>型号名称</dt><dd>Brother&nbsp;DCP-7195DW</dd><dt>页码计数器</dt><dd>65532</dd><dt>硒鼓单元*</dt><dd>0%</dd><dt>墨粉**</dt><dd>90%</dd><dt>扫描页码计数</dt><dd>14799<span class="unit">页</span></dd>"#;
        let info = parse_brother_info_html(info_html);
        assert_eq!(info.model_name.as_deref(), Some("Brother DCP-7195DW"));
        assert_eq!(info.toner_percent, Some(90));
        assert_eq!(info.drum_percent, Some(0));
        assert_eq!(info.total_pages, Some(65532));
        assert_eq!(info.scan_pages, Some(14799));
    }
}
