//! Server operations over the running binary: config hot reload during an active round and
//! the query server executing commands. Skipped without extracted data.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[path = "../../../tools/sl-bot/src/local_schema_version.rs"]
mod local_schema_version;
use local_schema_version::schema_version;

use litenet::{Config, DataReader, DataWriter, DeliveryMethod, Event, UdpHost};
use mirror_proto::{Batcher, Message, NetworkReader, message_id, unbatch, unpack};
use sl_console::query::{QueryMessage, encrypt_packet, password_key};

#[path = "support/graceful_server.rs"]
mod graceful_server;
use graceful_server::Server;

fn server_ops_guard() -> MutexGuard<'static, ()> {
    static SERVER_OPS: Mutex<()> = Mutex::new(());
    SERVER_OPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn reserve_game_port() -> (u16, UdpSocket, TcpListener) {
    // Both protocols can use the same number. Verify and hold both sockets through setup,
    // especially for fixtures that start the query service on the game port.
    for _ in 0..32 {
        let udp = UdpSocket::bind("127.0.0.1:0").expect("reserve the game port");
        let addr = udp.local_addr().expect("resolve the game port");
        if let Ok(tcp) = TcpListener::bind(addr) {
            return (addr.port(), udp, tcp);
        }
    }
    panic!("could not reserve a loopback port for both UDP and TCP");
}

fn request([major, minor, patch]: [u8; 3], challenge: Option<(i32, &[u8])>) -> Vec<u8> {
    let mut w = DataWriter::new();
    w.put_u8(0)
        .put_u8(major)
        .put_u8(minor)
        .put_u8(patch)
        .put_bool(false);
    match challenge {
        None => {
            w.put_i32(0);
        }
        Some((id, reply)) => {
            w.put_i32(id).put_bytes_with_length(reply);
        }
    }
    w.into_bytes()
}

/// Starts the binary with its own config and app folder; returns the server, its config
/// path, the app folder and the game port. `gameplay` is written to
/// `config/<port>/config_gameplay.txt` before startup (the game reads an existing file;
/// without ConfigTemplates it does not create one, exactly like the original).
fn start(data: &Path, settings: &str, gameplay: Option<&str>) -> (Server, PathBuf, PathBuf, u16) {
    start_reserved(data, settings, gameplay, &[], reserve_game_port())
}

fn start_reserved(
    data: &Path,
    settings: &str,
    gameplay: Option<&str>,
    extra: &[String],
    (port, udp, tcp): (u16, UdpSocket, TcpListener),
) -> (Server, PathBuf, PathBuf, u16) {
    let label = format!("{}-{port}", std::process::id());
    let config = std::env::temp_dir().join(format!("slrusted-ops-{label}.toml"));
    std::fs::write(&config, settings).unwrap();
    let app = std::env::temp_dir().join(format!("slrusted-ops-app-{label}"));
    if let Some(text) = gameplay {
        let dir = app.join("config").join(port.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config_gameplay.txt"), text).unwrap();
    }
    drop((udp, tcp));
    let child = Command::new(env!("CARGO_BIN_EXE_slrusted"))
        .arg("--config")
        .arg(&config)
        .args([
            "--bind",
            "127.0.0.1",
            "--offline",
            "--port",
            &port.to_string(),
            "--seed",
            "12345",
            "--data",
        ])
        .arg(data)
        .arg("-appdatapath")
        .arg(&app)
        .args(extra)
        .stdout(Stdio::inherit())
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    (Server(child), config, app, port)
}

fn join(server_addr: SocketAddr, data: &Path) -> (UdpHost, litenet::PeerId, u32) {
    let schema =
        sl_proto::Schema::load(&data.join("schema/schema.json")).expect("local test schema");
    let version =
        schema_version(schema.game_version.as_deref()).expect("validated local game version");
    let mut client = UdpHost::bind("127.0.0.1:0".parse().unwrap(), Config::default()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut challenge = None;
    while challenge.is_none() && Instant::now() < deadline {
        client.host.connect(server_addr, &request(version, None));
        challenge = client
            .run_until(
                Duration::from_millis(500),
                Duration::from_millis(5),
                |_, e| match e {
                    Event::Disconnected { data, .. } if data.first() == Some(&13) => {
                        let mut r = DataReader::new(&data[1..]);
                        let (_mode, id) = (r.get_u8().unwrap(), r.get_i32().unwrap());
                        Some((id, r.get_bytes_with_length().unwrap()))
                    }
                    _ => None,
                },
            )
            .unwrap();
    }
    let (id, bytes) = challenge.expect("challenge");
    let peer = client
        .host
        .connect(server_addr, &request(version, Some((id, &bytes))))
        .unwrap();
    let seed_id = message_id("MapGeneration.SeedSynchronizer+SeedMessage");
    let (mut scene, mut seed, mut sent) = (false, false, false);
    let own = client
        .run_until(
            Duration::from_secs(20),
            Duration::from_millis(5),
            |client, event| {
                let Event::Receive { data, .. } = event else {
                    return None;
                };
                for msg in unbatch(&data).unwrap().1 {
                    if unpack(msg).unwrap().0 == seed_id {
                        seed = true;
                    }
                    match Message::decode(msg).unwrap() {
                        Some(Message::Scene { .. }) => scene = true,
                        Some(Message::Spawn(s)) if s.is_local_player => return Some(s.net_id),
                        _ => {}
                    }
                }
                if scene && seed && !sent {
                    let mut b = Batcher::new(usize::MAX);
                    b.add_message(&Message::Ready.encode(), 0.0);
                    b.add_message(&Message::AddPlayer.encode(), 0.0);
                    client
                        .send(
                            peer,
                            0,
                            DeliveryMethod::ReliableOrdered,
                            &b.take_batch().unwrap(),
                        )
                        .unwrap();
                    sent = true;
                }
                None
            },
        )
        .unwrap()
        .expect("local player");
    (client, peer, own)
}

/// A minimal query client (the protocol of `sl_console::query`'s tests).
struct QueryClient {
    stream: TcpStream,
    key: [u8; 32],
    tx: u32,
}

impl QueryClient {
    fn connect(addr: SocketAddr, password: &str) -> std::io::Result<Self> {
        Self::connect_with_flags(addr, password, 0)
    }

    fn connect_with_flags(addr: SocketAddr, password: &str, flags: u8) -> std::io::Result<Self> {
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut length = [0u8; 2];
        stream.read_exact(&mut length)?;
        let mut body = vec![0u8; usize::from(u16::from_be_bytes(length))];
        stream.read_exact(&mut body)?;
        let challenge: [u8; 24] = body
            .get(10..34)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let key = password_key(password);
        let mut handshake = Vec::new();
        handshake.extend_from_slice(&u16::MAX.to_be_bytes());
        handshake.extend_from_slice(&unix_now().to_be_bytes());
        handshake.extend_from_slice(&challenge);
        handshake.push(flags);
        stream.write_all(&encrypt_packet(&handshake, &key))?;
        let mut client = Self { stream, key, tx: 0 };
        // "Authentication successful!"
        let welcome = client.read_message()?;
        assert_eq!(welcome.payload, b"Authentication successful!");
        Ok(client)
    }

    fn send_command(&mut self, command: &str) -> std::io::Result<()> {
        self.tx += 1;
        let message = QueryMessage {
            sequential_number: self.tx,
            timestamp: unix_now(),
            content_type: 0,
            payload: command.as_bytes().to_vec(),
        };
        self.stream
            .write_all(&encrypt_packet(&message.serialize(), &self.key))
    }

    fn read_message(&mut self) -> std::io::Result<QueryMessage> {
        let mut length = [0u8; 2];
        self.stream.read_exact(&mut length)?;
        let mut body = vec![0u8; usize::from(u16::from_be_bytes(length))];
        self.stream.read_exact(&mut body)?;
        let plain = sl_crypto::aes::decrypt(&body, &self.key)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
        QueryMessage::deserialize(&plain).ok_or_else(|| std::io::ErrorKind::InvalidData.into())
    }

    /// Reads messages until one contains `needle` (command replies carry `NAME#response`).
    fn wait_reply(&mut self, needle: &str) -> std::io::Result<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let message = self.read_message()?;
            let text = String::from_utf8_lossy(&message.payload).into_owned();
            if text.contains(needle) {
                return Ok(text);
            }
        }
        Err(std::io::ErrorKind::TimedOut.into())
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn data_present() -> Option<PathBuf> {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    (data.join("schema/schema.json").exists() && data.join("world/identities.json").exists())
        .then_some(data)
}

#[cfg(windows)]
fn wait_for_roaming_query(server: &mut Server, port: u16, log: &Path) -> QueryClient {
    let addr = ([127, 0, 0, 1], port).into();
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(status) = server.0.try_wait().expect("poll test server") {
            panic!(
                "Roaming test server exited before readiness ({status}):\n{}",
                std::fs::read_to_string(log).unwrap_or_default()
            );
        }
        let last_error = match QueryClient::connect(addr, "isolated-test-password") {
            Ok(client) => return client,
            Err(error) => error,
        };
        let output = std::fs::read_to_string(log).unwrap_or_default();
        if Instant::now() >= deadline || output.contains("Query server error:") {
            panic!("Roaming query at {addr} did not start ({last_error}):\n{output}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Exercise the real binary with an isolated Roaming folder and a first-start TOML.
#[cfg(windows)]
#[test]
fn roaming_config_drives_live_server_and_remote_admin() {
    let _serial = server_ops_guard();
    let Some(data) = data_present() else {
        eprintln!("skipped: extracted data missing");
        return;
    };
    let data = std::fs::canonicalize(data).unwrap();
    let (port, udp, tcp) = reserve_game_port();
    let root = std::env::temp_dir().join(format!("slrusted-roaming-{}-{port}", std::process::id()));
    let roaming = root.join("roaming");
    let config_dir = roaming
        .join("SCP Secret Laboratory")
        .join("config")
        .join(port.to_string());
    std::fs::create_dir_all(&config_dir).unwrap();
    let gameplay = config_dir.join("config_gameplay.txt");
    let remote_admin = config_dir.join("config_remoteadmin.txt");
    let query_settings = "enable_query: true\nquery_port_shift: 0\nquery_administrator_password: isolated-test-password\nquery_bind_ip1: 127.0.0.1\nquery_bind_ip2: \n";
    let game_text = format!(
        "server_name: Roaming Test\nmax_players: 31\nfriendly_fire: true\nserver_tickrate: 41\nlobby_waiting_time: 17\nauto_round_restart_time: 12\nmap_seed: 12345\n{query_settings}"
    );
    // UTF-8 BOM, CRLF and a comment are all handled by the game's file reader.
    std::fs::write(
        &gameplay,
        format!(
            "\u{feff}# isolated config\r\n{}",
            game_text.replace('\n', "\r\n")
        ),
    )
    .unwrap();
    let ra_text = sl_admin::permissions::DEFAULT_REMOTE_ADMIN_CONFIG
        .replace("Members:\n", "Members:\n - 1@steam: owner\n");
    std::fs::write(&remote_admin, &ra_text).unwrap();

    let startup_log = root.join("startup.log");
    let output = std::fs::File::create(&startup_log).unwrap();
    let error = output.try_clone().unwrap();
    drop((udp, tcp));
    let child = Command::new(env!("CARGO_BIN_EXE_slrusted"))
        .current_dir(&root)
        .env("APPDATA", &roaming)
        .args([
            "--bind",
            "127.0.0.1",
            "--offline",
            "--port",
            &port.to_string(),
            "--data",
        ])
        .arg(&data)
        .stdout(output)
        .stderr(error)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = Server(child);
    let mut query = wait_for_roaming_query(&mut server, port, &startup_log);
    query.send_command("/srvcfg").unwrap();
    let response = query.wait_reply("Extended server configuration:").unwrap();
    assert!(response.contains("Server name: Roaming Test"), "{response}");
    assert!(response.contains("Server max players: 31"), "{response}");
    assert!(response.contains("Friendly fire: True"), "{response}");
    assert!(response.contains("Map seed: 12345"), "{response}");
    query.send_command("/config value server_tickrate").unwrap();
    let response = query.wait_reply("The value of").unwrap();
    assert!(response.contains("41"), "{response}");
    query.send_command("/pm users").unwrap();
    assert!(
        query
            .wait_reply("Players with assigned groups:")
            .unwrap()
            .contains("1@steam - owner")
    );
    query.send_command("/pm group info owner").unwrap();
    let before_permissions = query.wait_reply("Details of group owner").unwrap();
    assert!(
        before_permissions.contains("Permissions:"),
        "{before_permissions}"
    );

    // A TOML section keeps the documented priority and is reflected by the live server.
    std::fs::write(root.join("slrusted.toml"), "[network]\nslots = 13\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        query.send_command("/srvcfg").unwrap();
        let response = query.wait_reply("Extended server configuration:").unwrap();
        if response.contains("Server max players: 13") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "TOML override was not applied: {response}"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
    // `ValueCommand` reads the raw game file; TOML and command-line overrides are deliberately
    // not reflected, exactly as on the vanilla server.
    query.send_command("/config value max_players").unwrap();
    let response = query.wait_reply("The value of").unwrap();
    assert!(response.contains("31"), "{response}");

    // Manual reload restores game precedence and refreshes Remote Admin membership.
    std::fs::write(root.join("slrusted.toml"), "# use the game config\n").unwrap();
    std::fs::write(
        &gameplay,
        game_text
            .replace("max_players: 31", "max_players: 22")
            .replace("friendly_fire: true", "friendly_fire: false"),
    )
    .unwrap();
    std::fs::write(
        &remote_admin,
        ra_text.replace("1@steam: owner", "1@steam: moderator"),
    )
    .unwrap();
    query.send_command("/config reload").unwrap();
    query
        .wait_reply("Configuration file successfully reloaded")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        query.send_command("/srvcfg").unwrap();
        let response = query.wait_reply("Extended server configuration:").unwrap();
        if response.contains("Server max players: 22") && response.contains("Friendly fire: False")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "game config reload was not applied: {response}"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
    query.send_command("/pm users").unwrap();
    assert!(
        query
            .wait_reply("Players with assigned groups:")
            .unwrap()
            .contains("1@steam - moderator")
    );
    query.send_command("/pm group info owner").unwrap();
    assert_eq!(
        query.wait_reply("Details of group owner").unwrap(),
        before_permissions
    );
    query
        .send_command("/config value query_administrator_password")
        .unwrap();
    assert!(query.wait_reply("security reasons").is_ok());

    writeln!(server.0.stdin.as_mut().unwrap(), "quit").unwrap();
    server.0.stdin.as_mut().unwrap().flush().unwrap();
    assert!(server.0.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn configpath_and_cli_overrides_survive_reload() {
    let _serial = server_ops_guard();
    let Some(data) = data_present() else {
        eprintln!("skipped: extracted data missing");
        return;
    };
    let reservation = reserve_game_port();
    let query_port = reservation.0;
    let custom = std::env::temp_dir().join(format!(
        "slrusted-configpath-{}-{query_port}",
        std::process::id()
    ));
    std::fs::create_dir_all(&custom).unwrap();
    let ra = sl_admin::permissions::DEFAULT_REMOTE_ADMIN_CONFIG
        .replace("Members:\n", "Members:\n - 2@steam: owner\n");
    std::fs::write(custom.join("config_remoteadmin.txt"), ra).unwrap();
    let extra = vec![
        "-configpath".to_owned(),
        custom.display().to_string(),
        "--slots".to_owned(),
        "19".to_owned(),
    ];
    let gameplay = custom.join("config_gameplay.txt");
    std::fs::write(&gameplay,
        "server_name: Config Path Test\nmax_players: 29\nenable_query: true\nquery_port_shift: 0\nquery_administrator_password: isolated-path-password\nquery_bind_ip1: 127.0.0.1\nquery_bind_ip2: \n",
    ).unwrap();
    let (mut server, toml, app, _) = start_reserved(&data, "", None, &extra, reservation);
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut query = None;
    while query.is_none() && Instant::now() < deadline {
        query = QueryClient::connect(
            ([127, 0, 0, 1], query_port).into(),
            "isolated-path-password",
        )
        .ok();
        if query.is_none() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let mut query = query.expect("query started from the configpath gameplay file");
    query.send_command("/config path").unwrap();
    let response = query.wait_reply("Configuration file path:").unwrap();
    assert!(
        response.contains(&custom.display().to_string()),
        "{response}"
    );
    query.send_command("/pm users").unwrap();
    assert!(
        query
            .wait_reply("Players with assigned groups:")
            .unwrap()
            .contains("2@steam - owner")
    );
    // The raw game file still says 29 even though `--slots 19` is the effective setting.
    query.send_command("/config value max_players").unwrap();
    let response = query.wait_reply("The value of").unwrap();
    assert!(response.contains("29"), "{response}");
    std::fs::write(&toml, "[network]\nslots = 25\n").unwrap();
    query.send_command("/config reload").unwrap();
    query
        .wait_reply("Configuration file successfully reloaded")
        .unwrap();
    std::thread::sleep(Duration::from_millis(1600));
    query.send_command("/srvcfg").unwrap();
    let response = query.wait_reply("Extended server configuration:").unwrap();
    assert!(response.contains("Server max players: 19"), "{response}");
    writeln!(server.0.stdin.as_mut().unwrap(), "quit").unwrap();
    server.0.stdin.as_mut().unwrap().flush().unwrap();
    assert!(server.0.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(custom);
    let _ = std::fs::remove_dir_all(app);
    let _ = std::fs::remove_file(toml);
}

/// The ServerConfigSynchronizer's ServerName as an EntityState delta reaches the client.
fn wait_server_name(client: &mut UdpHost, net_id: u32, name: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    let needle = {
        let mut w = mirror_proto::NetworkWriter::new();
        w.write_string(Some(name));
        w.into_bytes()
    };
    while Instant::now() < deadline {
        client.poll().unwrap();
        while let Some(event) = client.host.poll_event() {
            let Event::Receive { data, .. } = event else {
                continue;
            };
            for m in unbatch(&data).unwrap().1 {
                if let Ok(Some(Message::EntityState {
                    net_id: id,
                    payload,
                })) = Message::decode(m)
                    && id == net_id
                    && payload.windows(needle.len()).any(|w| w == needle)
                {
                    return true;
                }
            }
        }
        client.flush().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// Hot reload during an active round: the server name reaches the client through
/// ServerConfigSynchronizer, a bad update keeps the running settings, and the round and the
/// UDP connection survive throughout.
#[test]
fn config_hot_reload_during_an_active_round() {
    let _serial = server_ops_guard();
    let Some(data) = data_present() else {
        eprintln!("skipped: extracted data missing");
        return;
    };
    let (mut server, config, app, port) = start(
        &data,
        "[lobby]\nplayer_list_title = \"Before Reload\"\n[network]\nslots = 20\n",
        Some("server_name: Ops Test\n"),
    );
    let (mut client, _peer, own_net_id) = join(([127, 0, 0, 1], port).into(), &data);

    // The scene's ServerConfigSynchronizer object: find its net id from the spawn payloads.
    let schema = sl_proto::Schema::load(&data.join("schema/schema.json")).unwrap();
    let templates =
        sl_proto::Templates::load(&schema, &data.join("world/identities.json")).unwrap();
    let sync_template = templates
        .scene
        .iter()
        .find(|t| t.behaviour_index("ServerConfigSynchronizer").is_some())
        .expect("ServerConfigSynchronizer scene object");
    let sync_net_id = (1..=templates.scene.len() as u32)
        .find(|&id| {
            // Scene objects spawn first, in template order.
            templates.scene[(id - 1) as usize].scene_id == sync_template.scene_id
        })
        .expect("synchronizer net id");

    // Start the round: our player gets a role.
    writeln!(server.0.stdin.as_mut().unwrap(), "forcestart").unwrap();
    server.0.stdin.as_mut().unwrap().flush().unwrap();
    let role_sync = message_id("PlayerRoles.RoleSyncInfo");
    let mut role = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while role.is_none() && Instant::now() < deadline {
        client.poll().unwrap();
        while let Some(event) = client.host.poll_event() {
            let Event::Receive { data, .. } = event else {
                continue;
            };
            for m in unbatch(&data).unwrap().1 {
                let (id, payload) = unpack(m).unwrap();
                if id == role_sync {
                    let mut r = NetworkReader::new(payload);
                    if r.read_u32().unwrap() == own_net_id {
                        role = Some(r.read_i8().unwrap());
                    }
                }
            }
        }
        client.flush().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(role.is_some(), "the round started");

    // The game config file exists under config/<port>/; the TOML [lobby] section wins over
    // it, so change the TOML to reload the server name.
    let gameplay = app
        .join("config")
        .join(port.to_string())
        .join("config_gameplay.txt");
    assert!(gameplay.exists(), "config_gameplay.txt present");
    std::fs::write(
        &config,
        "[lobby]\nplayer_list_title = \"After Reload\"\n[network]\nslots = 25\n",
    )
    .unwrap();
    assert!(
        wait_server_name(&mut client, sync_net_id, "After Reload"),
        "the new server name reached the client mid-round"
    );

    // A broken update must not apply: the running name stays.
    std::fs::write(&config, "[lobby]\nplayer_list_title = ").unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    // The connection is alive and the round still runs: a role change works.
    writeln!(server.0.stdin.as_mut().unwrap(), "/forceclass 2 Scientist").unwrap();
    server.0.stdin.as_mut().unwrap().flush().unwrap();
    let mut changed = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !changed && Instant::now() < deadline {
        client.poll().unwrap();
        while let Some(event) = client.host.poll_event() {
            match event {
                Event::Receive { data, .. } => {
                    for m in unbatch(&data).unwrap().1 {
                        let (id, payload) = unpack(m).unwrap();
                        if id == role_sync {
                            let mut r = NetworkReader::new(payload);
                            if r.read_u32().unwrap() == own_net_id && r.read_i8().unwrap() == 6 {
                                changed = true;
                            }
                        }
                    }
                }
                Event::Disconnected { .. } => panic!("a bad config update broke the session"),
                _ => {}
            }
        }
        client.flush().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(changed, "the round survived the failed reload");

    // Restore a valid config and reload once more; then quit cleanly.
    std::fs::write(
        &config,
        "[lobby]\nplayer_list_title = \"Final Name\"\n[network]\nslots = 25\n",
    )
    .unwrap();
    assert!(wait_server_name(&mut client, sync_net_id, "Final Name"));
    writeln!(server.0.stdin.as_mut().unwrap(), "quit").unwrap();
    server.0.stdin.as_mut().unwrap().flush().unwrap();
    assert!(server.0.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&app);
    let _ = std::fs::remove_file(&config);
}

/// The query server runs commands through the dispatcher with the client's permissions.
#[test]
fn query_server_executes_commands_with_permissions() {
    let _serial = server_ops_guard();
    let Some(data) = data_present() else {
        eprintln!("skipped: extracted data missing");
        return;
    };
    // The query port is the game port + shift. Start the server first (the helper picks the
    // game port), then enable query through the game config file; the hot reload starts it.
    let query_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (mut server, config, app, port) = start(&data, "", Some("server_name: Ops Test\n"));
    let shift = i32::from(query_port) - i32::from(port);
    let gameplay = app
        .join("config")
        .join(port.to_string())
        .join("config_gameplay.txt");
    std::fs::write(
        &gameplay,
        format!(
            "enable_query: true\nquery_port_shift: {shift}\nquery_administrator_password: correct horse\nquery_bind_ip1: 127.0.0.1\nquery_bind_ip2: \n"
        ),
    )
    .unwrap();
    let query_addr: SocketAddr = ([127, 0, 0, 1], query_port).into();
    let mut client = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while client.is_none() && Instant::now() < deadline {
        client = QueryClient::connect(query_addr, "correct horse").ok();
        if client.is_none() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let mut client = client.expect("query server started after the config reload");

    // Handshake subscriptions must receive formatted ServerLogs entries from all modules,
    // not just unformatted Query connection events.
    let mut subscriber = QueryClient::connect_with_flags(
        query_addr,
        "correct horse",
        sl_console::query::ClientFlags::SUBSCRIBE_SERVER_LOGS.0,
    )
    .unwrap();
    assert!(
        subscriber
            .wait_reply("subscribed to live server logs")
            .is_ok()
    );
    client
        .send_command("/setconfig FRIENDLY_FIRE true")
        .unwrap();
    client.wait_reply("SETCONFIG#").unwrap();
    let entry = subscriber
        .wait_reply("changed server configuration: FRIENDLY_FIRE: true")
        .unwrap();
    assert!(entry.contains("| Remote Admin"), "{entry}");
    assert!(entry.contains("| Administrative |"), "{entry}");

    // A console command: players lists the connected players (none yet).
    client.send_command("players").unwrap();
    let reply = client.wait_reply("List of players").unwrap();
    assert!(reply.contains("(0)"), "no players yet: {reply}");

    // An RA command through '/': forceclass needs the player id; the host is 1.
    client.send_command("/forceclass 1 Scientist").unwrap();
    let reply = client.wait_reply("FORCECLASS#").unwrap();
    assert!(reply.contains("Done!"), "{reply}");

    // Dummy commands execute in the running server without creating a transport peer.
    client.send_command("/dummy spawn QueryBot").unwrap();
    client.wait_reply("A dummy has been spawned.").unwrap();
    client.send_command("players").unwrap();
    let reply = client.wait_reply("List of players").unwrap();
    assert!(!reply.contains("QueryBot"), "{reply}");
    client.send_command("/dummy destroy all").unwrap();
    client
        .wait_reply("All dummies have been destroyed.")
        .unwrap();

    // config value reads the game file but refuses the query password.
    client.send_command("/config value enable_query").unwrap();
    let reply = client.wait_reply("CONFIG#").unwrap();
    assert!(reply.contains("true"), "{reply}");
    client
        .send_command("/config value query_administrator_password")
        .unwrap();
    let reply = client.wait_reply("CONFIG#").unwrap();
    assert!(reply.contains("security reasons"), "{reply}");

    // The query command lists this client.
    client.send_command("query").unwrap();
    let reply = client.wait_reply("Connected query clients").unwrap();
    assert!(reply.contains("Query ("), "{reply}");

    // A wrong password never authenticates.
    assert!(QueryClient::connect(query_addr, "wrong password").is_err());

    // Quit through the query server (needs -y); the game process exits cleanly.
    client.send_command("quit").unwrap();
    let reply = client.wait_reply("WARNING").unwrap();
    assert!(reply.contains("-y"), "{reply}");
    client.send_command("quit -y").unwrap();
    let _ = client.wait_reply("GOODBYE");
    assert!(server.0.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&app);
    let _ = std::fs::remove_file(&config);
}

/// A query client without ServerConsoleCommands cannot run console commands.
#[test]
fn query_permissions_are_enforced() {
    let _serial = server_ops_guard();
    let Some(data) = data_present() else {
        eprintln!("skipped: extracted data missing");
        return;
    };
    let query_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (mut server, config, app, port) = start(&data, "", Some("server_name: Ops Test\n"));
    let shift = i32::from(query_port) - i32::from(port);
    // query_permissions 0 grants nothing.
    let gameplay = app
        .join("config")
        .join(port.to_string())
        .join("config_gameplay.txt");
    std::fs::write(
        &gameplay,
        format!(
            "enable_query: true\nquery_port_shift: {shift}\nquery_administrator_password: correct horse\nquery_bind_ip1: 127.0.0.1\nquery_bind_ip2: \nquery_permissions: 0\n"
        ),
    )
    .unwrap();
    let query_addr: SocketAddr = ([127, 0, 0, 1], query_port).into();
    let mut client = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while client.is_none() && Instant::now() < deadline {
        client = QueryClient::connect(query_addr, "correct horse").ok();
        if client.is_none() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let mut client = client.expect("query server started after the config reload");
    // players needs PlayerSensitiveDataAccess, which query_permissions 0 does not grant.
    client.send_command("players").unwrap();
    let reply = client.wait_reply("permissions").unwrap();
    assert!(reply.contains("PlayerSensitiveDataAccess"), "{reply}");
    // A console command needs ServerConsoleCommands.
    client.send_command("query").unwrap();
    let reply = client.wait_reply("permissions").unwrap();
    assert!(reply.contains("ServerConsoleCommands"), "{reply}");
    // The client can still disconnect itself.
    client.send_command("disconnect").unwrap();
    let reply = client.wait_reply("Closing connection").unwrap();
    assert!(reply.contains("Closing"), "{reply}");
    writeln!(server.0.stdin.as_mut().unwrap(), "quit").unwrap();
    server.0.stdin.as_mut().unwrap().flush().unwrap();
    assert!(server.0.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&app);
    let _ = std::fs::remove_file(&config);
}
