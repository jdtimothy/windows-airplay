//! Raw RTSP walkthrough: prints exactly what goes on the wire and what
//! comes back, with a generous timeout.
//!
//! ```text
//! cargo run -p raop --example raw -- 192.168.5.122
//! ```

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn main() {
    let host = std::env::args().nth(1).unwrap_or_else(|| "192.168.5.122".into());
    let mut s = TcpStream::connect(format!("{host}:7000")).expect("tcp connect");
    s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    let local_ip = s.local_addr().unwrap().ip().to_string();
    println!("local {local_ip} -> {host}");

    let sdp = format!(
        "v=0\r\n\
         o=iTunes 4242 0 IN IP4 {local_ip}\r\n\
         s=iTunes\r\n\
         c=IN IP4 {host}\r\n\
         t=0 0\r\n\
         m=audio 0 RTP/AVP 96\r\n\
         a=rtpmap:96 L16/44100/2\r\n\
         a=fmtp:96 352 0 16 40 10 14 2 255 0 0 44100\r\n"
    );

    let req = format!(
        "ANNOUNCE rtsp://{local_ip}/4242 RTSP/1.0\r\n\
         CSeq: 1\r\n\
         User-Agent: AirPlay/550.10\r\n\
         DACP-ID: 11223344\r\n\
         Active-Remote: 55667788\r\n\
         Client-Instance: 11223344\r\n\
         Content-Type: application/sdp\r\n\
         Content-Length: {}\r\n\
         \r\n{}",
        sdp.len(),
        sdp
    );
    println!(">>> {}", req.replace("\r\n", "\n    "));
    let t0 = Instant::now();
    s.write_all(req.as_bytes()).unwrap();
    s.flush().unwrap();

    let mut buf = vec![0u8; 4096];
    match s.read(&mut buf) {
        Ok(0) => println!("<<< connection closed by receiver after {:?}", t0.elapsed()),
        Ok(n) => println!(
            "<<< after {:?}:\n{}",
            t0.elapsed(),
            String::from_utf8_lossy(&buf[..n]).replace("\r\n", "\n    ")
        ),
        Err(e) => println!("<<< read error after {:?}: {e}", t0.elapsed()),
    }
}
