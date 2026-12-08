//! Minimal blocking RTSP client (RTSP/1.0 over TCP).
//!
//! The receiver answers each request with `RTSP/1.0 <code> <reason>`,
//! headers, and an optional body sized by `Content-Length`. Requests must
//! carry a monotonically increasing `CSeq`; RAOP also expects the
//! `DACP-ID` / `Active-Remote` / `Client-Instance` triples (pyatv sends
//! random 8-hex-digit values, and so do we).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub const USER_AGENT: &str = "AirPlay/550.10";

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub struct RtspClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    cseq: u32,
    /// `rtsp://<local-ip>/<n>` — RAOP senders address their own instance.
    pub uri: String,
    pub local_ip: String,
    remote_host: String,
    session_id: u32,
}

fn random_hex8() -> String {
    format!("{:08X}", (ntp_like_nanos() & 0xFFFF_FFFF) as u32)
}

/// Cheap time-derived pseudo-randomness: these ids are opaque to the receiver.
fn ntp_like_nanos() -> u64 {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    n ^ ((std::process::id() as u64) << 17)
}

impl RtspClient {
    pub fn connect(host: &str, port: u16) -> io::Result<RtspClient> {
        // HomePods delay the TCP handshake on port 7000 when they are
        // finishing another stream, and occasionally drop the first SYN
        // outright. A few short attempts beat one long OS timeout.
        let addr: std::net::SocketAddr = format!("{host}:{port}")
            .parse()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let mut last_err = None;
        let mut stream = None;
        for attempt in 0..6 {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(4)) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => {
                    if std::env::var_os("WA_RTSP_DEBUG").is_some() {
                        eprintln!("  rtsp connect attempt {} to {addr} failed: {e}", attempt + 1);
                    }
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(250 * (attempt + 1)));
                }
            }
        }
        let stream = stream.ok_or_else(|| {
            last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "connect failed"))
        })?;
        stream.set_read_timeout(Some(Duration::from_secs(8)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        stream.set_nodelay(true)?;
        let local_ip = stream.local_addr()?.ip().to_string();
        let reader = BufReader::new(stream.try_clone()?);
        let session_id = 1_000 + (ntp_like_nanos() % 90_000) as u32;
        Ok(RtspClient {
            stream,
            reader,
            cseq: 1,
            uri: format!("rtsp://{local_ip}/{session_id}"),
            local_ip,
            remote_host: host.to_string(),
            session_id,
        })
    }

    /// The receiver's address, as connected.
    pub fn remote_host(&self) -> &str {
        &self.remote_host
    }

    pub fn session_id(&self) -> u32 {
        self.session_id
    }

    pub fn request(
        &mut self,
        method: &str,
        headers: &[(&str, String)],
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> io::Result<Response> {
        let cseq = self.cseq;
        self.cseq += 1;

        let mut msg = String::new();
        msg.push_str(&format!("{method} {} RTSP/1.0\r\n", self.uri));
        msg.push_str(&format!("CSeq: {cseq}\r\n"));
        msg.push_str(&format!("User-Agent: {USER_AGENT}\r\n"));
        msg.push_str(&format!("DACP-ID: {}\r\n", random_hex8()));
        msg.push_str(&format!("Active-Remote: {}\r\n", random_hex8()));
        msg.push_str(&format!("Client-Instance: {}\r\n", random_hex8()));
        if let Some(ct) = content_type {
            msg.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        let body = body.unwrap_or(&[]);
        if !body.is_empty() {
            msg.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        for (k, v) in headers {
            msg.push_str(&format!("{k}: {v}\r\n"));
        }
        msg.push_str("\r\n");

        if std::env::var_os("WA_RTSP_DEBUG").is_some() {
            eprintln!(">>> {msg}{}", String::from_utf8_lossy(body));
        }
        self.stream.write_all(msg.as_bytes())?;
        self.stream.write_all(body)?;
        self.stream.flush()?;

        loop {
            let resp = self.read_response()?;
            // Skip 1xx interim responses (e.g. 100 Continue).
            if resp.status >= 200 || resp.status == 0 {
                return Ok(resp);
            }
        }
    }

    fn read_response(&mut self) -> io::Result<Response> {
        let mut status_line = String::new();
        if self.reader.read_line(&mut status_line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "receiver closed the RTSP connection",
            ));
        }
        if std::env::var_os("WA_RTSP_DEBUG").is_some() {
            eprintln!("<<< {}", status_line.trim_end());
        }
        let mut parts = status_line.split_whitespace();
        let _proto = parts.next();
        let status: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);

        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }

        let len: usize = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        if len > 0 {
            self.reader.read_exact(&mut body)?;
        }

        Ok(Response {
            status,
            headers,
            body,
        })
    }
}
