//! A deliberately small HTTP/1.1 GET client for loopback endpoints.
//!
//! The monitor only talks to `http://` loopback servers it was pointed at. No redirects, no
//! proxies, no TLS, no cookies and a hard response cap keep the surface tiny. A missing or
//! malformed response is an error; the caller marks the connection stale and retries.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(900);
const READ_TIMEOUT: Duration = Duration::from_millis(1200);
const WRITE_TIMEOUT: Duration = Duration::from_millis(900);
const TOTAL_TIMEOUT: Duration = Duration::from_millis(2500);
pub const MAX_RESPONSE: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpUrl {
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl HttpUrl {
    fn host_header(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn socket_addrs(&self) -> Result<Vec<SocketAddr>, String> {
        let allowed_host = self.host.eq_ignore_ascii_case("localhost")
            || self
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if !allowed_host {
            return Err("only loopback addresses are allowed".into());
        }
        let addresses: Vec<_> = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|error| format!("resolve {}: {error}", self.host))?
            .filter(|address| address.ip().is_loopback())
            .collect();
        if addresses.is_empty() {
            return Err("host did not resolve to a loopback address".into());
        }
        Ok(addresses)
    }
}

/// Parses `http://host[:port][/path]`. `https` is rejected explicitly: the telemetry endpoint
/// is loopback-only plain HTTP by design.
pub fn parse_http_url(input: &str) -> Result<HttpUrl, String> {
    let trimmed = input.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| format!("{input:?} is not an http:// URL"))?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(index) => {
            let path = &rest[index..];
            let path = path.split('#').next().unwrap_or(path);
            (
                &rest[..index],
                if path.starts_with('/') { path } else { "/" },
            )
        }
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("{input:?} has no host"));
    }
    let (host, port) = if let Some(after) = authority.strip_prefix('[') {
        let end = after
            .find(']')
            .ok_or_else(|| format!("{input:?} has an unterminated IPv6 host"))?;
        let host = &after[..end];
        let port = match after[end + 1..].strip_prefix(':') {
            Some(port) => port
                .parse::<u16>()
                .map_err(|_| format!("{input:?} has an invalid port"))?,
            None if after[end + 1..].is_empty() => 80,
            None => return Err(format!("{input:?} has trailing characters after the host")),
        };
        (host.to_owned(), port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if host.contains(':') {
            // More than one colon without brackets is an unbracketed IPv6 literal.
            (authority.to_owned(), 80)
        } else {
            (
                host.to_owned(),
                port.parse::<u16>()
                    .map_err(|_| format!("{input:?} has an invalid port"))?,
            )
        }
    } else {
        (authority.to_owned(), 80)
    };
    Ok(HttpUrl {
        host,
        port,
        path: path.to_owned(),
    })
}

/// Performs one GET and returns the response body. The response is bounded by
/// [`MAX_RESPONSE`] and the whole exchange by a short deadline.
pub fn get(url: &HttpUrl) -> Result<Vec<u8>, String> {
    let addresses = url.socket_addrs()?;
    if addresses.is_empty() {
        return Err(format!("{} resolved to no address", url.host));
    }
    let mut last_error = String::from("connection failed");
    let mut stream = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(error) => last_error = format!("connect {address}: {error}"),
        }
    }
    let mut stream = stream.ok_or(last_error)?;
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: sl-monitor/{}\r\n\
Accept: application/json, text/plain\r\nConnection: close\r\n\r\n",
        url.path,
        url.host_header(),
        env!("CARGO_PKG_VERSION")
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("request: {error}"))?;
    stream
        .flush()
        .map_err(|error| format!("request: {error}"))?;

    let started = Instant::now();
    let mut raw = Vec::with_capacity(16 * 1024);
    let mut chunk = [0u8; 16 * 1024];
    loop {
        if started.elapsed() > TOTAL_TIMEOUT {
            return Err("response timed out".into());
        }
        if raw.len() >= MAX_RESPONSE {
            return Err(format!("response exceeds {MAX_RESPONSE} bytes"));
        }
        let read = stream
            .read(&mut chunk)
            .map_err(|error| format!("read: {error}"))?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read]);
        if complete_content_length_response(&raw) {
            break;
        }
    }
    let (status, headers, body) = split_response(&raw)?;
    if !(200..300).contains(&status) {
        let snippet = String::from_utf8_lossy(&body[..body.len().min(80)]);
        return Err(format!("HTTP {status}: {snippet}"));
    }
    if headers.iter().any(|(name, value)| {
        name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    }) {
        return decode_chunked(body);
    }
    if let Some(length) = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
    {
        if length > MAX_RESPONSE {
            return Err(format!("Content-Length {length} exceeds the limit"));
        }
        if body.len() < length {
            return Err(format!("truncated body: {} of {length} bytes", body.len()));
        }
        return Ok(body[..length].to_vec());
    }
    Ok(body.to_vec())
}

// Do not wait for EOF once the complete framed body has arrived: some peers reset on close.
fn complete_content_length_response(raw: &[u8]) -> bool {
    let Ok((_, headers, body)) = split_response(raw) else {
        return false;
    };
    if headers.iter().any(|(name, value)| {
        name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    }) {
        return false;
    }
    headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .is_some_and(|length| length <= MAX_RESPONSE && body.len() >= length)
}

type ResponseParts<'a> = (u16, Vec<(String, String)>, &'a [u8]);

fn split_response(raw: &[u8]) -> Result<ResponseParts<'_>, String> {
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "response has no header terminator".to_owned())?;
    let header = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| "response headers are not UTF-8".to_owned())?;
    let mut lines = header.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| format!("invalid status line {status_line:?}"))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    Ok((status, headers, &raw[header_end + 4..]))
}

fn decode_chunked(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| "chunk header truncated".to_owned())?;
        let size_text = std::str::from_utf8(&body[..line_end])
            .map_err(|_| "chunk size is not UTF-8".to_owned())?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("invalid chunk size {size_text:?}"))?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size {
            return Err("chunk body truncated".into());
        }
        out.extend_from_slice(&body[..size]);
        if out.len() > MAX_RESPONSE {
            return Err("chunked body exceeds the limit".into());
        }
        body = &body[size..];
        if body.starts_with(b"\r\n") {
            body = &body[2..];
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn refuses_remote_hosts_before_connecting() {
        let url = super::parse_http_url("http://192.0.2.1:9700/").unwrap();
        assert!(url.socket_addrs().is_err());
        let url = super::parse_http_url("http://example.invalid:9700/").unwrap();
        assert!(url.socket_addrs().is_err());
        let url = super::parse_http_url("http://127.0.0.1:9700/").unwrap();
        assert!(url.socket_addrs().is_ok());
    }

    #[test]
    fn complete_response_does_not_require_connection_close() {
        assert!(!super::complete_content_length_response(
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabc"
        ));
        assert!(super::complete_content_length_response(
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd"
        ));
        assert!(!super::complete_content_length_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 4\r\n\r\nabcd"
        ));
    }

    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn parses_hosts_ports_and_paths() {
        assert_eq!(
            parse_http_url("http://127.0.0.1:9700/v1/snapshot").unwrap(),
            HttpUrl {
                host: "127.0.0.1".into(),
                port: 9700,
                path: "/v1/snapshot".into()
            }
        );
        assert_eq!(parse_http_url("http://localhost").unwrap().port, 80);
        assert_eq!(
            parse_http_url("http://[::1]:9091/metrics").unwrap().host,
            "::1"
        );
        assert!(parse_http_url("https://127.0.0.1/").is_err());
    }

    #[test]
    fn reads_a_content_length_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 512];
            let _ = stream.read(&mut request);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\npayload")
                .unwrap();
        });
        let body = get(&parse_http_url(&format!("http://{address}/")).unwrap()).unwrap();
        server.join().unwrap();
        assert_eq!(body, b"payload");
    }

    #[test]
    fn decodes_chunked_responses_and_reports_status_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 512];
            let _ = stream.read(&mut request);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
                )
                .unwrap();
        });
        let url = parse_http_url(&format!("http://{address}/")).unwrap();
        assert_eq!(get(&url).unwrap(), b"hello");
        server.join().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 512];
            let _ = stream.read(&mut request);
            stream
                .write_all(b"HTTP/1.1 503 Nope\r\nContent-Length: 3\r\n\r\nbad")
                .unwrap();
        });
        let url = parse_http_url(&format!("http://{address}/")).unwrap();
        assert!(get(&url).is_err());
        server.join().unwrap();
    }
}
