//! Tiny keep-alive HTTP/1.1 client for the HAP endpoints on port 7000.
//!
//! HAP pairing for AirPlay runs over **plain** HTTP (no TLS) on the AirPlay
//! port, with `Content-Type: application/octet-stream` bodies. One TCP
//! connection carries the whole handshake because the receiver ties the
//! pairing attempt to the connection.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

pub struct Http {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    host: String,
    port: u16,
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
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Http {
            stream,
            reader,
            host: host.to_string(),
            port,
        })
    }

    pub fn post(&mut self, path: &str, headers: &[(&str, &str)], body: &[u8]) -> io::Result<Response> {
        let mut req = String::new();
        req.push_str(&format!("POST {path} HTTP/1.1\r\nHost: {}:{}\r\n", self.host, self.port));
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));

        if std::env::var_os("WA_HAP_DEBUG").is_some() {
            eprintln!(">>> POST {path} ({} body bytes)\n{}", body.len(), req);
        }
        self.stream.write_all(req.as_bytes())?;
        self.stream.write_all(body)?;
        self.stream.flush()?;
        self.read_response()
    }

    fn read_response(&mut self) -> io::Result<Response> {
        let mut status_line = String::new();
        if self.reader.read_line(&mut status_line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "receiver closed the pairing connection",
            ));
        }
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let mut len = 0usize;
        let mut chunked = false;
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                break;
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let k = k.to_ascii_lowercase();
                let v = v.trim();
                if k == "content-length" {
                    len = v.parse().unwrap_or(0);
                } else if k == "transfer-encoding" && v.eq_ignore_ascii_case("chunked") {
                    chunked = true;
                }
            }
        }

        if std::env::var_os("WA_HAP_DEBUG").is_some() {
            eprintln!("<<< {status} len={len} chunked={chunked}");
        }

        let mut body = vec![0u8; len];
        if len > 0 {
            self.reader.read_exact(&mut body)?;
        }
        // HAP endpoints never chunk, but if one ever does, closing the
        // connection is the safe fallback: the caller reconnects.
        if chunked {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "chunked responses are not supported",
            ));
        }
        Ok(Response { status, body })
    }
}
