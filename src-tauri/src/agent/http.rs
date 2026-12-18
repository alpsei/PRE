//! A small HTTP/1.1 client over `std::net::TcpStream` (no new crate; ADL-0017).
//!
//! Plain `http://` only, `Connection: close`, no redirects, bounded in time and size. That is all
//! an OpenAI-compatible local server needs.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use super::endpoint::Endpoint;

/// A reply is never larger than this (a chat answer is a few KiB).
pub const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_HEAD_LINE: usize = 16 * 1024;
const MAX_HEADERS: usize = 100;

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Reads one `\n`-terminated line, refusing lines that never end.
fn read_line<R: BufRead>(r: &mut R, deadline: Instant) -> Result<String, String> {
    let mut line = Vec::new();
    loop {
        if Instant::now() > deadline {
            return Err("the server took too long to answer".into());
        }
        let buf = r.fill_buf().map_err(io_err)?;
        if buf.is_empty() {
            return Err("the server closed the connection early".into());
        }
        let (take, found) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        line.extend_from_slice(&buf[..take]);
        r.consume(take);
        if line.len() > MAX_HEAD_LINE {
            return Err("the server sent an oversized header line".into());
        }
        if found {
            return Ok(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_string());
        }
    }
}

fn io_err(e: std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => "the server took too long to answer".into(),
        _ => format!("network error: {e}"),
    }
}

fn read_exact_limited<R: Read>(r: &mut R, mut n: usize, out: &mut Vec<u8>, max: usize, deadline: Instant) -> Result<(), String> {
    if out.len() + n > max {
        return Err(format!("the reply is larger than {} KiB", max / 1024));
    }
    let mut chunk = [0u8; 8192];
    while n > 0 {
        if Instant::now() > deadline {
            return Err("the server took too long to answer".into());
        }
        let want = n.min(chunk.len());
        let got = r.read(&mut chunk[..want]).map_err(io_err)?;
        if got == 0 {
            return Err("the server closed the connection before the reply was complete".into());
        }
        out.extend_from_slice(&chunk[..got]);
        n -= got;
    }
    Ok(())
}

/// Parses a response from `r`. Pure over any reader, so it is tested with plain bytes.
pub fn read_response<R: Read>(r: R, max_body: usize, deadline: Instant) -> Result<Response, String> {
    let mut r = BufReader::new(r);
    let status_line = read_line(&mut r, deadline)?;
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    if !proto.starts_with("HTTP/1.") {
        return Err("the server did not answer with HTTP".into());
    }
    let status: u16 = parts.next().and_then(|s| s.parse().ok()).ok_or("the server sent no status code")?;

    let (mut length, mut chunked) = (None::<usize>, false);
    for n in 0.. {
        let line = read_line(&mut r, deadline)?;
        if line.is_empty() {
            break;
        }
        if n >= MAX_HEADERS {
            return Err("the server sent too many headers".into());
        }
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            if k.eq_ignore_ascii_case("content-length") {
                length = Some(v.parse().map_err(|_| "the server sent a bad Content-Length")?);
            } else if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    // Informational and empty replies carry no body.
    if status == 204 || status == 304 || (100..200).contains(&status) {
        return Ok(Response { status, body: Vec::new() });
    }

    let mut body = Vec::new();
    if chunked {
        loop {
            let size_line = read_line(&mut r, deadline)?;
            let hex = size_line.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(hex, 16).map_err(|_| "the server sent a bad chunk size")?;
            if size == 0 {
                // Trailers, up to the blank line (a missing blank line at EOF is tolerated).
                while read_line(&mut r, deadline).is_ok_and(|l| !l.is_empty()) {}
                break;
            }
            read_exact_limited(&mut r, size, &mut body, max_body, deadline)?;
            let end = read_line(&mut r, deadline)?;
            if !end.is_empty() {
                return Err("the server sent a malformed chunk".into());
            }
        }
    } else if let Some(n) = length {
        read_exact_limited(&mut r, n, &mut body, max_body, deadline)?;
    } else {
        // No length: the body ends when the server closes the connection.
        let mut chunk = [0u8; 8192];
        loop {
            if Instant::now() > deadline {
                return Err("the server took too long to answer".into());
            }
            match r.read(&mut chunk).map_err(io_err)? {
                0 => break,
                got => {
                    if body.len() + got > max_body {
                        return Err(format!("the reply is larger than {} KiB", max_body / 1024));
                    }
                    body.extend_from_slice(&chunk[..got]);
                }
            }
        }
    }
    Ok(Response { status, body })
}

/// Builds the request bytes. `extra` header values must already be free of line breaks.
pub fn build_request(method: &str, path: &str, host: &str, extra: &[(&str, &str)], body: Option<&[u8]>) -> Vec<u8> {
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept: application/json\r\nUser-Agent: PRE-agent\r\n");
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if let Some(b) = body {
        out.extend_from_slice(b);
    }
    out
}

/// One request/response exchange. `suffix` is appended to the endpoint's base path (`/chat/completions`).
pub fn request(ep: &Endpoint, method: &str, suffix: &str, extra: &[(&str, &str)], body: Option<&[u8]>, timeout: Duration) -> Result<Response, String> {
    // Header values are built by the caller from user settings; refuse anything that could add a header.
    if extra.iter().any(|(k, v)| k.chars().chain(v.chars()).any(|c| c == '\r' || c == '\n')) {
        return Err("a header contains a line break".into());
    }
    let deadline = Instant::now() + timeout;
    let mut stream = None;
    let mut last = String::from("no address to connect to");
    for addr in ep.resolve()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = format!("cannot connect to {addr}: {e}. Is the model server running?"),
        }
    }
    let mut stream = stream.ok_or(last)?;
    stream.set_read_timeout(Some(timeout)).map_err(io_err)?;
    stream.set_write_timeout(Some(timeout)).map_err(io_err)?;
    let path = format!("{}{}", ep.base_path, suffix);
    stream.write_all(&build_request(method, &path, &ep.host_header(), extra, body)).map_err(io_err)?;
    let resp = read_response(&mut stream, MAX_BODY, deadline)?;
    if (300..400).contains(&resp.status) {
        return Err(format!("the server answered with a redirect ({}), which is not followed", resp.status));
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse(raw: &[u8]) -> Result<Response, String> {
        read_response(Cursor::new(raw.to_vec()), 1024, Instant::now() + Duration::from_secs(5))
    }

    #[test]
    fn content_length_chunked_and_close_delimited_bodies_are_read() {
        let r = parse(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}").unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"{\"ok\":true}"[..]));
        let r = parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\nX-Trailer: 1\r\n\r\n").unwrap();
        assert_eq!(r.body, b"hello world");
        let r = parse(b"HTTP/1.0 200 OK\r\n\r\nuntil the end").unwrap();
        assert_eq!(r.body, b"until the end");
        let r = parse(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
        assert!(r.body.is_empty());
        let r = parse(b"HTTP/1.1 500 Oops\r\nContent-Length: 3\r\n\r\nerr").unwrap();
        assert_eq!((r.status, r.body.as_slice()), (500, &b"err"[..]));
    }

    #[test]
    fn broken_oversized_and_truncated_replies_are_errors() {
        assert!(parse(b"garbage\r\n\r\n").unwrap_err().contains("HTTP"));
        assert!(parse(b"").unwrap_err().contains("closed"));
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nshort").unwrap_err().contains("before the reply was complete"));
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 999999\r\n\r\n").unwrap_err().contains("larger than"));
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n").unwrap_err().contains("Content-Length"));
        assert!(parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nZZ\r\n").unwrap_err().contains("chunk size"));
        assert!(parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabXX\r\n").unwrap_err().contains("malformed"));
        let mut big = b"HTTP/1.0 200 OK\r\n\r\n".to_vec();
        big.extend(std::iter::repeat_n(b'x', 5000));
        assert!(parse(&big).unwrap_err().contains("larger than"));
        let mut long = b"HTTP/1.1 200 OK\r\nX: ".to_vec();
        long.extend(std::iter::repeat_n(b'a', MAX_HEAD_LINE + 10));
        assert!(parse(&long).unwrap_err().contains("oversized"));
    }

    #[test]
    fn the_request_is_well_formed() {
        let raw = String::from_utf8(build_request("POST", "/v1/chat/completions", "127.0.0.1:11434", &[("Authorization", "Bearer k")], Some(b"{}"))).unwrap();
        assert!(raw.starts_with("POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:11434\r\n"));
        assert!(raw.contains("Authorization: Bearer k\r\n") && raw.contains("Content-Length: 2\r\n"));
        assert!(raw.ends_with("\r\n\r\n{}"));
        let get = String::from_utf8(build_request("GET", "/v1/models", "localhost", &[], None)).unwrap();
        assert!(!get.contains("Content-Length") && get.ends_with("\r\n\r\n"));
    }

    #[test]
    fn a_header_with_a_line_break_is_refused_before_anything_is_sent() {
        let ep = super::super::endpoint::parse("http://127.0.0.1:9/v1", false).unwrap();
        let err = request(&ep, "GET", "/models", &[("Authorization", "Bearer x\r\nEvil: 1")], None, Duration::from_secs(1)).unwrap_err();
        assert!(err.contains("line break"));
    }

    /// A real exchange over the loopback interface with a throw-away listener in this test process.
    #[test]
    fn a_real_loopback_exchange_works_and_a_silent_server_times_out() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            // First connection: answer. Second: accept and say nothing.
            let (mut s, _) = listener.accept().unwrap();
            let mut seen = vec![0u8; 4096];
            let n = s.read(&mut seen).unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi").unwrap();
            let (silent, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            drop(silent);
            String::from_utf8_lossy(&seen[..n]).into_owned()
        });
        let ep = super::super::endpoint::parse(&format!("http://127.0.0.1:{port}/v1"), false).unwrap();
        let r = request(&ep, "POST", "/chat/completions", &[("Authorization", "Bearer k")], Some(b"{}"), Duration::from_secs(5)).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"hi"[..]));
        let err = request(&ep, "GET", "/models", &[], None, Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("too long"), "{err}");
        let sent = server.join().unwrap();
        assert!(sent.starts_with("POST /v1/chat/completions HTTP/1.1") && sent.contains("Bearer k"), "{sent}");
    }
}
