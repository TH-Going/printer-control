use serde::{Deserialize, Serialize};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// 4-byte protocol magic for Printer Control Relay v1.
pub const MAGIC: &[u8; 4] = b"PCR1";
/// Maximum allowed pre-shared token length in bytes.
pub const MAX_TOKEN_LEN: usize = 128;

/// Logical tunnel channel multiplexed over the single Linux relay TCP port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Channel {
    /// Raw TCP print stream forwarded to printer port 9100.
    Print = 0x01,
    /// HTTP stream forwarded to printer web port 80 (status.html / information.html / admin UI).
    Http = 0x02,
    /// Lightweight connectivity check that does not wake the printer.
    Ping = 0x03,
    /// Query lightweight in-memory relay telemetry (JSON response).
    RelayInfo = 0x04,
    /// Stream hosted Windows signed driver zip directly from Linux relay host.
    WindowsDriver = 0x05,
    /// IPP/AirPrint stream forwarded to printer port 631 (enables native macOS IPP Everywhere duplex).
    Ipp = 0x06,
}

impl Channel {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0x01 => Some(Self::Print),
            0x02 => Some(Self::Http),
            0x03 => Some(Self::Ping),
            0x04 => Some(Self::RelayInfo),
            0x05 => Some(Self::WindowsDriver),
            0x06 => Some(Self::Ipp),
            _ => None,
        }
    }
}

/// 1-byte server handshake reply code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HandshakeStatus {
    Ok = 0x00,
    Unauthorized = 0x01,
    UpstreamUnreachable = 0x02,
    BadRequest = 0x03,
    Busy = 0x04,
    NotFound = 0x05,
}

impl HandshakeStatus {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0x00 => Some(Self::Ok),
            0x01 => Some(Self::Unauthorized),
            0x02 => Some(Self::UpstreamUnreachable),
            0x03 => Some(Self::BadRequest),
            0x04 => Some(Self::Busy),
            0x05 => Some(Self::NotFound),
            _ => None,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unauthorized => "Token 校验失败，请检查客户端与 Linux 中转器密钥是否一致",
            Self::UpstreamUnreachable => "Linux 中转器无法连接目标打印机端口",
            Self::BadRequest => "协议握手格式无效",
            Self::Busy => "打印中转通道正忙",
            Self::NotFound => "Linux 中转器未托管对应的驱动包",
        }
    }
}

/// Decoded client handshake request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeRequest {
    pub channel: Channel,
    pub token: String,
}

/// Lightweight telemetry returned over [`Channel::RelayInfo`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayTelemetry {
    pub printer_ip: String,
    pub print_port: u16,
    pub http_port: u16,
    pub bind_source_ip: Option<String>,
    pub active_print_sessions: u64,
    pub active_print_bytes: u64,
    pub total_print_sessions: u64,
    pub uptime_secs: u64,
    #[serde(default)]
    pub has_windows_driver: bool,
}

/// Constant-time byte slice comparison to avoid timing leaks on token checks.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Write a PCR1 client handshake frame.
pub async fn write_handshake_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    channel: Channel,
    token: &str,
) -> io::Result<()> {
    let token_bytes = token.as_bytes();
    if token_bytes.len() > MAX_TOKEN_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "token exceeds 128 bytes",
        ));
    }
    let mut buf = Vec::with_capacity(6 + token_bytes.len());
    buf.extend_from_slice(MAGIC);
    buf.push(channel as u8);
    buf.push(token_bytes.len() as u8);
    buf.extend_from_slice(token_bytes);
    writer.write_all(&buf).await?;
    writer.flush().await
}

/// Read and validate a PCR1 client handshake frame.
pub async fn read_handshake_request<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> io::Result<HandshakeRequest> {
    let mut header = [0u8; 6];
    reader.read_exact(&mut header).await?;
    if &header[0..4] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid PCR1 magic header",
        ));
    }
    let channel = Channel::from_byte(header[4]).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "unknown PCR1 channel byte")
    })?;
    let token_len = header[5] as usize;
    if token_len > MAX_TOKEN_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token length exceeds limit",
        ));
    }
    let mut token_buf = vec![0u8; token_len];
    if token_len > 0 {
        reader.read_exact(&mut token_buf).await?;
    }
    let token = String::from_utf8(token_buf).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "token is not valid UTF-8")
    })?;
    Ok(HandshakeRequest { channel, token })
}

/// Write 1-byte handshake status from server to client.
pub async fn write_handshake_status<W: AsyncWrite + Unpin>(
    writer: &mut W,
    status: HandshakeStatus,
) -> io::Result<()> {
    writer.write_all(&[status as u8]).await?;
    writer.flush().await
}

/// Read 1-byte handshake status on client.
pub async fn read_handshake_status<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> io::Result<HandshakeStatus> {
    let mut b = [0u8; 1];
    reader.read_exact(&mut b).await?;
    HandshakeStatus::from_byte(b[0]).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "unknown handshake status byte")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn roundtrip_handshake_and_status() {
        let (mut client, mut server) = tokio::io::duplex(256);
        let send = tokio::spawn(async move {
            write_handshake_request(&mut client, Channel::Print, "secret-token-123")
                .await
                .unwrap();
            let st = read_handshake_status(&mut client).await.unwrap();
            assert_eq!(st, HandshakeStatus::Ok);
        });

        let req = read_handshake_request(&mut server).await.unwrap();
        assert_eq!(req.channel, Channel::Print);
        assert_eq!(req.token, "secret-token-123");
        write_handshake_status(&mut server, HandshakeStatus::Ok)
            .await
            .unwrap();
        send.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_bad_magic() {
        let (mut client, mut server) = tokio::io::duplex(64);
        client.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        let err = read_handshake_request(&mut server).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn constant_time_token_comparison() {
        assert!(constant_time_eq(b"abc123", b"abc123"));
        assert!(!constant_time_eq(b"abc123", b"abc124"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }
}
