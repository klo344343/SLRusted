//! Launching and driving a private SLRusted server for tests: a temporary config and app
//! folder, console commands over stdin, log capture, and graceful cleanup.

use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

/// A running private server. Drop requests a graceful shutdown; it never kills the process.
pub struct TestServer {
    child: Child,
    pub port: u16,
    pub addr: SocketAddr,
    pub log_path: PathBuf,
    dir: PathBuf,
}

pub struct ServerOptions {
    pub seed: i32,
    pub slots: u32,
    pub tickrate: Option<u32>,
    /// Extra TOML appended to the generated config (sections like `[gameplay]`).
    pub settings: String,
    /// Path to the server binary; defaults to `target/release/slrusted` next to the workspace.
    pub binary: Option<PathBuf>,
    /// The extracted data directory.
    pub data: PathBuf,
    /// An `override_password` for `config_remoteadmin.txt` (offline RA login for bots).
    pub ra_password: Option<String>,
}

impl ServerOptions {
    pub fn new(data: impl Into<PathBuf>) -> Self {
        Self {
            seed: 12345,
            slots: 20,
            tickrate: None,
            settings: String::new(),
            binary: None,
            data: data.into(),
            ra_password: None,
        }
    }
}

fn binary_path(root: &Path, suffix: &str) -> PathBuf {
    root.join("target/release")
        .join(format!("slrusted{suffix}"))
}

/// Default server binary for the current platform.
pub fn default_binary() -> PathBuf {
    // tools/sl-bot -> workspace root -> target/release/slrusted(.exe)
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    binary_path(&root, std::env::consts::EXE_SUFFIX)
}

impl TestServer {
    /// Starts the server offline on a free loopback port and waits until it answers preauth.
    pub fn start(options: ServerOptions) -> Result<Self, String> {
        let port = std::net::UdpSocket::bind("127.0.0.1:0")
            .map_err(|e| e.to_string())?
            .local_addr()
            .map_err(|e| e.to_string())?
            .port();
        let dir = std::env::temp_dir().join(format!("sl-bot-server-{port}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let config = dir.join("slrusted.toml");
        let settings = format!(
            "[network]\nslots = {}\n{}\n[world]\nseed = {}\n\n{}",
            options.slots,
            options
                .tickrate
                .map_or_else(String::new, |n| format!("tickrate = {n}\n")),
            options.seed,
            options.settings
        );
        std::fs::write(&config, settings).map_err(|e| e.to_string())?;
        let log_path = dir.join("server.log");
        let log = std::fs::File::create(&log_path).map_err(|e| e.to_string())?;
        let err_path = dir.join("server.err.log");
        let err = std::fs::File::create(&err_path).map_err(|e| e.to_string())?;
        let binary = options.binary.unwrap_or_else(default_binary);
        let mut command = Command::new(&binary);
        if std::env::var("SLRUSTED_SSS_TRACE").is_ok() {
            command.env("SLRUSTED_SSS_TRACE", "1");
        }
        // Pre-create the RA config with an override password when requested, so bots can log
        // in through the game's own offline password mechanism.
        if let Some(password) = &options.ra_password {
            let config_dir = dir.join("app/config").join(port.to_string());
            std::fs::create_dir_all(&config_dir).map_err(|e| e.to_string())?;
            let text = sl_admin::permissions::DEFAULT_REMOTE_ADMIN_CONFIG.replace(
                "override_password: none",
                &format!("override_password: {password}"),
            );
            std::fs::write(config_dir.join("config_remoteadmin.txt"), text)
                .map_err(|e| e.to_string())?;
        }
        let child = command
            .arg("--config")
            .arg(&config)
            .args([
                "--bind",
                "127.0.0.1",
                "--offline",
                "--port",
                &port.to_string(),
                "--data",
            ])
            .arg(&options.data)
            .arg("-appdatapath")
            .arg(dir.join("app"))
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err))
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawning {}: {e}", binary.display()))?;
        let mut server = Self {
            child,
            port,
            addr: ([127, 0, 0, 1], port).into(),
            log_path,
            dir,
        };
        // Wait for the console to report the loaded admin config: the round scene, the
        // listening socket and the console are all up by then.
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if Instant::now() > deadline {
                return Err(format!(
                    "server did not start in 120 s; log:\n{}",
                    server.log_tail(40)
                ));
            }
            if let Some(status) = server.child.try_wait().map_err(|e| e.to_string())? {
                return Err(format!(
                    "server exited early ({status}); log:\n{}",
                    server.log_tail(40)
                ));
            }
            let text = std::fs::read_to_string(&server.log_path).unwrap_or_default();
            if text.contains("Config files loaded from") {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(server)
    }

    /// Sends a console command line (game console, or `/...` for Remote Admin).
    pub fn console(&mut self, line: &str) -> Result<(), String> {
        let stdin: &mut ChildStdin = self.child.stdin.as_mut().ok_or("no stdin")?;
        writeln!(stdin, "{line}").map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())
    }

    /// The last `lines` lines of the server log (stdout and stderr combined).
    pub fn log_tail(&self, lines: usize) -> String {
        let mut text = std::fs::read_to_string(&self.log_path).unwrap_or_default();
        if let Ok(err) = std::fs::read_to_string(self.dir.join("server.err.log"))
            && !err.is_empty()
        {
            text.push_str("\n[stderr]\n");
            text.push_str(&err);
        }
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }

    pub fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log_path).unwrap_or_default()
    }

    /// Waits until the log contains `needle`.
    pub fn wait_log(&self, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.log_text().contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Asks the server to quit and waits for a clean exit.
    pub fn stop(mut self) -> Result<(), String> {
        self.console("quit")?;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            match self.child.try_wait().map_err(|e| e.to_string())? {
                Some(status) if status.success() => {
                    if std::env::var("SLBOT_KEEP_SERVER_DIR").is_err() {
                        let _ = std::fs::remove_dir_all(&self.dir);
                    }
                    return Ok(());
                }
                Some(status) => return Err(format!("server exited with {status}")),
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        Err("server did not quit in 15 s".into())
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let mut exited = matches!(self.child.try_wait(), Ok(Some(_)));
        if !exited {
            let _ = self.console("quit");
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    exited = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        if !exited {
            eprintln!(
                "test server {} did not exit after quit; its files remain at {}",
                self.child.id(),
                self.dir.display()
            );
        } else if std::env::var("SLBOT_KEEP_SERVER_DIR").is_err() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    #[test]
    fn server_binary_uses_platform_suffix() {
        let root = Path::new("workspace");
        assert_eq!(binary_path(root, ""), root.join("target/release/slrusted"));
        assert_eq!(
            binary_path(root, ".exe"),
            root.join("target/release/slrusted.exe")
        );
    }

    #[test]
    fn graceful_shutdown_helper() {
        let Some(marker) = std::env::var_os("SLBOT_TEST_QUIT_MARKER") else {
            return;
        };
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if line == "quit" {
                std::fs::write(marker, "quit received").unwrap();
                break;
            }
        }
    }

    #[test]
    fn dropping_server_requests_quit() {
        let root = std::env::temp_dir().join(format!("sl-bot-drop-test-{}", std::process::id()));
        let dir = root.join("server");
        std::fs::create_dir_all(&dir).unwrap();
        let marker = root.join("quit-marker");
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "server::tests::graceful_shutdown_helper",
                "--nocapture",
            ])
            .env("SLBOT_TEST_QUIT_MARKER", &marker)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        drop(TestServer {
            child,
            port: 0,
            addr: ([127, 0, 0, 1], 0).into(),
            log_path: dir.join("server.log"),
            dir,
        });
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "quit received");
        std::fs::remove_file(marker).unwrap();
        if std::env::var("SLBOT_KEEP_SERVER_DIR").is_err() {
            std::fs::remove_dir(root).unwrap();
        }
    }
}
