//! A tiny loopback-only, read-only HTTP endpoint for [`crate::Snapshot`].
//!
//! Design constraints:
//! * the bind address must be loopback; there is no remote configuration surface;
//! * only `GET /v1/snapshot` and `GET /v1/health` are served, every other method or path is
//!   refused;
//! * requests are bounded and every connection has read/write timeouts, so a stuck client can
//!   never block the game thread (which never touches the socket at all);
//! * publishing swaps one `Arc<Snapshot>` under a short write lock. Serialization happens on
//!   the endpoint thread, not on the game thread.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::Snapshot;

const MAX_REQUEST: usize = 8 * 1024;
const IO_TIMEOUT: Duration = Duration::from_millis(1500);
const ACCEPT_POLL: Duration = Duration::from_millis(20);
const SNAPSHOT_PATH: &str = "/v1/snapshot";
const HEALTH_PATH: &str = "/v1/health";

/// A running telemetry endpoint. Dropping it stops the accept thread.
pub struct TelemetryServer {
    address: SocketAddr,
    state: Arc<RwLock<Arc<Snapshot>>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TelemetryServer {
    /// Binds `bind` and starts serving. Non-loopback addresses are rejected with
    /// `InvalidInput`; the caller may treat that as "telemetry stayed disabled".
    pub fn start(bind: SocketAddr) -> std::io::Result<Self> {
        if !bind.ip().is_loopback() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "monitor telemetry only binds a loopback address",
            ));
        }
        let listener = TcpListener::bind(bind)?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let state = Arc::new(RwLock::new(Arc::new(Snapshot::empty())));
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_state = state.clone();
        let thread_shutdown = shutdown.clone();
        let handle = thread::Builder::new()
            .name("sl-telemetry".into())
            .spawn(move || accept_loop(listener, thread_state, thread_shutdown))?;
        Ok(Self {
            address,
            state,
            shutdown,
            handle: Some(handle),
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Replaces the published snapshot. The previous snapshot is dropped after the lock is
    /// released; the game thread only clones an `Arc`.
    pub fn publish(&self, snapshot: Snapshot) {
        let snapshot = Arc::new(snapshot);
        match self.state.write() {
            Ok(mut guard) => *guard = snapshot,
            // A poisoned lock means a reader panicked; the endpoint is still safe to use, so
            // recover the data instead of losing telemetry.
            Err(poisoned) => *poisoned.into_inner() = snapshot,
        }
    }

    /// The currently published snapshot, for tests and local diagnostics.
    pub fn current(&self) -> Arc<Snapshot> {
        match self.state.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

impl Drop for TelemetryServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(
    listener: TcpListener,
    state: Arc<RwLock<Arc<Snapshot>>>,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _peer)) => serve(stream, &state),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            // A transient accept error must not kill the endpoint.
            Err(_) => thread::sleep(ACCEPT_POLL),
        }
    }
}

fn serve(mut stream: TcpStream, state: &RwLock<Arc<Snapshot>>) {
    // Accepted sockets can inherit the listener's nonblocking mode on Windows. The
    // dedicated telemetry thread uses bounded blocking I/O, never the game thread.
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut buffer = [0u8; MAX_REQUEST];
    let mut used = 0;
    loop {
        match stream.read(&mut buffer[used..]) {
            Ok(0) => break,
            Ok(read) => {
                used += read;
                if buffer[..used]
                    .windows(4)
                    .any(|window| window == b"\r\n\r\n")
                    || used == buffer.len()
                {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let request = String::from_utf8_lossy(&buffer[..used]);
    let mut parts = request.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let (status, body) = match (method, target) {
        ("GET", SNAPSHOT_PATH) => {
            let snapshot = match state.read() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            };
            match serde_json::to_vec(&*snapshot) {
                Ok(body) => ("200 OK", body),
                Err(_) => (
                    "500 Internal Server Error",
                    b"serialization failed".to_vec(),
                ),
            }
        }
        ("GET", HEALTH_PATH) => ("200 OK", br#"{"ok":true,"read_only":true}"#.to_vec()),
        ("GET", _) => ("404 Not Found", b"not found".to_vec()),
        _ => ("405 Method Not Allowed", b"read-only endpoint".to_vec()),
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{NetworkSection, Snapshot};

    fn get(address: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn serves_snapshot_and_health_and_refuses_writes() {
        let server = TelemetryServer::start("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = server.address();
        let mut snapshot = Snapshot::empty();
        snapshot.server.pid = Some(1234);
        snapshot.network = Some(NetworkSection {
            bytes_in_total: Some(42),
            ..NetworkSection::default()
        });
        server.publish(snapshot);

        let response = get(
            address,
            "GET /v1/snapshot HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.contains("\"pid\":1234"));
        assert!(response.contains("\"bytes_in_total\":42"));

        let health = get(address, "GET /v1/health HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(health.contains("\"read_only\":true"));

        let post = get(address, "POST /v1/snapshot HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(post.starts_with("HTTP/1.1 405"));
        let missing = get(address, "GET /admin HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(missing.starts_with("HTTP/1.1 404"));
    }

    #[test]
    fn delayed_request_is_not_dropped_as_would_block() {
        let server = TelemetryServer::start("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut stream = TcpStream::connect(server.address()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        stream
            .write_all(b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"));
    }

    #[test]
    fn refuses_non_loopback_bind() {
        let error = TelemetryServer::start("0.0.0.0:0".parse().unwrap())
            .err()
            .expect("non-loopback bind must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn publish_replaces_the_snapshot() {
        let server = TelemetryServer::start("127.0.0.1:0".parse().unwrap()).unwrap();
        assert_eq!(server.current().server.pid, None);
        let mut snapshot = Snapshot::empty();
        snapshot.server.pid = Some(9);
        server.publish(snapshot);
        assert_eq!(server.current().server.pid, Some(9));
    }
}
