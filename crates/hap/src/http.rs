//! HTTP/RTSP over the AirPlay control port, plaintext until pairing finishes
//! and ChaCha20-Poly1305 framed afterwards.
//!
//! HAP pairs over plain HTTP on port 7000; the *same* TCP connection is then
//! upgraded in place — every subsequent byte in both directions is a HAP
//! frame (`cipher::Framed`). `upgrade()` flips the mode, `request()` and
//! `rtsp()` work before and after, and the response parser is buffered so
//! frames that straddle TCP reads are reassembled correctly.

use crate::cipher::{CipherError, Framed};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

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

pub struct Http {
    stream: TcpStream,
    host: String,
    port: u16,
    framed: Option<Framed>,
    wire: Vec<u8>,
    plain: Vec<u8>,
    cseq: u32,
    /// RTSP session id, once SETUP has assigned one.
    session: Option<String>,
}

impl Http {
    pub fn connect(host: &str, port: u16) -> io::Result<Http> {
        let addr = format!("{host}:{port}")
            .to_socket_addrs()?
            .find(|a| a.is_ipv4())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no IPv4 address"))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        stream.set_nodelay(true)?;
        Ok(Http {
            stream,
            host: host.to_string(),
            port,
            framed: None,
            wire: Vec::new(),
            plain: Vec::new(),
            cseq: 1,
            session: None,
        })
    }

    pub fn upgrade(&mut self, write: &[u8; 32], read: &[u8; 32]) {
        self.framed = Some(Framed::new(write, read));
        self.wire.clear();
        self.plain.clear();
    }

    pub fn is_encrypted(&self) -> bool {
        self.framed.is_some()
    }

    pub fn local_ip(&self) -> io::Result<String> {
        Ok(self.stream.local_addr()?.ip().to_string())
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Remember the `Session` header from a SETUP reply.
    pub fn set_session(&mut self, id: impl Into<String>) {
        self.session = Some(id.into());
    }

    pub fn post(
        &mut self,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> io::Result<Response> {
        self.request("POST", path, headers, body)
    }

    pub fn get(&mut self, path: &str, headers: &[(&str, &str)]) -> io::Result<Response> {
        self.request("GET", path, headers, &[])
    }

    pub fn request(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> io::Result<Response> {
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\n",
            self.host, self.port
        );
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        if !body.is_empty() || method != "GET" {
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");
        self.exchange(head, body)
    }

    /// Send an RTSP/1.0 request on the (encrypted) control channel.
    pub fn rtsp(
        &mut self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> io::Result<Response> {
        let cseq = self.cseq;
        self.cseq += 1;
        let mut head = format!("{method} {uri} RTSP/1.0\r\nCSeq: {cseq}\r\n");
        head.push_str("User-Agent: AirPlay/550.10\r\n");
        head.push_str("DACP-ID: 4C6F7265 6D497073\r\n");
        head.push_str("Active-Remote: 1234567890\r\n");
        head.push_str("Client-Instance: 4C6F7265 6D497073\r\n");
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        if !body.is_empty() {
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");
        self.exchange(head, body)
    }

    fn exchange(&mut self, head: String, body: &[u8]) -> io::Result<Response> {
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(body);

        if std::env::var_os("WA_HAP_DEBUG").is_some() {
            eprintln!(
                ">>> ({} bytes, encrypted={})\n{}",
                body.len(),
                self.is_encrypted(),
                String::from_utf8_lossy(&bytes)
            );
        }

        match &mut self.framed {
            Some(framed) => {
                let sealed = framed.seal(&bytes);
                self.stream.write_all(&sealed)?;
            }
            None => self.stream.write_all(&bytes)?,
        }
        self.stream.flush()?;
        self.read_response()
    }

    fn fill(&mut self) -> io::Result<()> {
        let mut buf = [0u8; 8192];
        let n = self.stream.read(&mut buf)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "receiver closed the control connection",
            ));
        }
        match &mut self.framed {
            Some(framed) => {
                self.wire.extend_from_slice(&buf[..n]);
                let plain = framed.open(&mut self.wire).map_err(|e| match e {
                    CipherError::Auth => {
                        io::Error::new(io::ErrorKind::InvalidData, "HAP frame auth failed")
                    }
                    other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
                })?;
                self.plain.extend_from_slice(&plain);
            }
            None => self.plain.extend_from_slice(&buf[..n]),
        }
        Ok(())
    }

    fn read_response(&mut self) -> io::Result<Response> {
        loop {
            if let Some((head_end, status, len)) = parse_head(&self.plain) {
                if self.plain.len() >= head_end + len {
                    let head = String::from_utf8_lossy(&self.plain[..head_end]).to_string();
                    let body = self.plain[head_end..head_end + len].to_vec();
                    self.plain.drain(..head_end + len);

                    let headers: Vec<(String, String)> = head
                        .split("\r\n")
                        .skip(1)
                        .filter_map(|line| line.split_once(':'))
                        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                        .collect();
                    if std::env::var_os("WA_HAP_DEBUG").is_some() {
                        eprintln!("<<< {status} body={} bytes", body.len());
                    }
                    return Ok(Response {
                        status,
                        headers,
                        body,
                    });
                }
            }
            self.fill()?;
        }
    }
}

fn parse_head(buf: &[u8]) -> Option<(usize, u16, usize)> {
    let sep = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = &buf[..sep];
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let status: u16 = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let mut len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    Some((sep + 4, status, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_and_content_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nServer: AirTunes\r\n\r\nhello";
        let (body_start, status, len) = parse_head(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(len, 5);
        assert_eq!(&raw[body_start..body_start + len], b"hello");
    }

    #[test]
    fn incomplete_head_is_none() {
        assert!(parse_head(b"HTTP/1.1 200 OK\r\nContent-Len").is_none());
    }
}
