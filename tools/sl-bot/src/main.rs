//! The sl-bot command line: `join` (one interactive bot), `run` (scenarios), `load` (a bounded
//! multi-bot session). All modes target a local offline server only.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use sl_bot::{Bot, Scenario, ServerOptions, TestServer};

fn usage() -> ! {
    eprintln!(
        "usage:
  sl-bot run --data DIR [--binary PATH] [--report DIR] SCENARIO.toml...
  sl-bot join --data DIR [--binary PATH] [--seed N] [--nick NAME] [--seconds N]
  sl-bot load --data DIR [--binary PATH] [--clients N] [--seconds N] [--seed N]
              [--profile smoke|stress] [--metrics] [--churn] [--restart] [--report DIR] [--distinct-loopback] [--tickrate N] [--voice-speakers N]
              [--runtime-mode sequential|fixed|auto|bounded_hybrid] [--runtime-workers N] [--rapier-workers N] [--phase-aware-cpu]
              [--physics-min-queries N] [--motor-min-players N] [--settle-seconds N] [--dummies N] [--dummy-follow] [--pickup-waves N]

All modes start a private offline server on loopback (or join --server ADDR).
The bot is a protocol test client, not a game client: no rendering, no physics,
no production authentication."
    );
    std::process::exit(2);
}

struct Args {
    mode: String,
    data: PathBuf,
    binary: Option<PathBuf>,
    report: Option<PathBuf>,
    seed: i32,
    nick: String,
    seconds: f64,
    settle_seconds: f64,
    clients: usize,
    dummies: usize,
    dummy_follow: bool,
    pickup_waves: usize,
    churn: bool,
    distinct_loopback: bool,
    tickrate: Option<u32>,
    voice_speakers: usize,
    runtime_mode: Option<String>,
    runtime_workers: Option<usize>,
    rapier_workers: Option<usize>,
    physics_min_queries: Option<usize>,
    motor_min_players: Option<usize>,
    phase_aware_cpu: bool,
    restart: bool,
    server_addr: Option<String>,
    files: Vec<PathBuf>,
    metrics: bool,
    profile: Option<String>,
}

fn parse_args() -> Args {
    let mut args = Args {
        mode: String::new(),
        data: PathBuf::from("data"),
        binary: None,
        report: None,
        seed: 12345,
        nick: "SLBot".into(),
        seconds: 30.0,
        settle_seconds: 0.0,
        clients: 1,
        dummies: 0,
        dummy_follow: false,
        pickup_waves: 0,
        churn: false,
        distinct_loopback: false,
        tickrate: None,
        voice_speakers: 0,
        runtime_mode: None,
        runtime_workers: None,
        rapier_workers: None,
        physics_min_queries: None,
        motor_min_players: None,
        phase_aware_cpu: false,
        restart: false,
        server_addr: None,
        files: Vec::new(),
        metrics: false,
        profile: None,
    };
    let mut clients_set = false;
    let mut seconds_set = false;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "run" | "join" | "load" if args.mode.is_empty() => args.mode = arg,
            "--data" => args.data = it.next().map(PathBuf::from).unwrap_or_else(|| usage()),
            "--binary" => {
                args.binary = Some(it.next().map(PathBuf::from).unwrap_or_else(|| usage()))
            }
            "--report" => {
                args.report = Some(it.next().map(PathBuf::from).unwrap_or_else(|| usage()))
            }
            "--seed" => {
                args.seed = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--nick" => args.nick = it.next().unwrap_or_else(|| usage()),
            "--seconds" => {
                seconds_set = true;
                args.seconds = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--settle-seconds" => {
                args.settle_seconds = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage());
            }
            "--clients" => {
                clients_set = true;
                args.clients = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--dummies" => {
                args.dummies = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage());
            }
            "--dummy-follow" => args.dummy_follow = true,
            "--pickup-waves" => {
                args.pickup_waves = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage());
            }
            "--phase-aware-cpu" => args.phase_aware_cpu = true,
            "--churn" => args.churn = true,
            "--distinct-loopback" => args.distinct_loopback = true,
            "--voice-speakers" => {
                args.voice_speakers = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--runtime-mode" => args.runtime_mode = Some(it.next().unwrap_or_else(|| usage())),
            "--runtime-workers" => {
                args.runtime_workers = Some(
                    it.next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            "--rapier-workers" => {
                args.rapier_workers = Some(
                    it.next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            "--physics-min-queries" => {
                args.physics_min_queries = Some(
                    it.next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            "--motor-min-players" => {
                args.motor_min_players = Some(
                    it.next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or_else(|| usage()),
                );
            }
            "--tickrate" => {
                args.tickrate = Some(
                    it.next()
                        .and_then(|v| v.parse().ok())
                        .filter(|v| *v > 0)
                        .unwrap_or_else(|| usage()),
                )
            }
            "--restart" => args.restart = true,
            "--metrics" => args.metrics = true,
            "--profile" => args.profile = Some(it.next().unwrap_or_else(|| usage())),
            "--server" => args.server_addr = Some(it.next().unwrap_or_else(|| usage())),
            "--help" | "-h" => usage(),
            other if other.starts_with('-') => usage(),
            _ => args.files.push(PathBuf::from(arg)),
        }
    }
    if args.mode.is_empty() {
        usage();
    }
    if let Some(profile) = &args.profile {
        if args.mode != "load" {
            usage();
        }
        let (clients, seconds, churn, restart) = match profile.as_str() {
            "smoke" => (2, 6.0, false, false),
            "stress" => (10, 45.0, true, true),
            _ => usage(),
        };
        if !clients_set {
            args.clients = clients;
        }
        if !seconds_set {
            args.seconds = seconds;
        }
        args.churn |= churn;
        args.restart |= restart;
        args.metrics = true;
    }
    if args.distinct_loopback && (args.mode != "load" || args.clients > 253) {
        usage();
    }
    if args.tickrate.is_some() && args.mode != "load" {
        usage();
    }
    if args.settle_seconds != 0.0 && args.mode != "load" {
        usage();
    }
    if (args.runtime_mode.is_some()
        || args.runtime_workers.is_some()
        || args.rapier_workers.is_some()
        || args.physics_min_queries.is_some()
        || args.motor_min_players.is_some()
        || args.dummies > 0
        || args.dummy_follow
        || args.phase_aware_cpu)
        && args.mode != "load"
    {
        usage();
    }
    if runtime_settings(
        args.runtime_mode.as_deref(),
        args.runtime_workers,
        args.rapier_workers,
        args.physics_min_queries,
        args.motor_min_players,
    )
    .is_err()
    {
        usage();
    }
    if args.voice_speakers > 0
        && (args.mode != "load"
            || args.clients > 200
            || args.voice_speakers > args.clients
            || args.churn
            || args.restart
            || args.dummies > 0
            || args.seconds > 60.0)
    {
        usage();
    }
    if args.dummy_follow && (args.dummies == 0 || args.clients != 1) {
        usage();
    }
    if args.pickup_waves > 0
        && (args.mode != "load"
            || args.dummies == 0
            || args.pickup_waves > 5
            || args.seconds < 3.0
            || args.restart
            || args.churn)
    {
        usage();
    }
    if !valid_settle_seconds(args.settle_seconds)
        || !args.seconds.is_finite()
        || args.seconds < 0.0
        || Duration::try_from_secs_f64(args.seconds).is_err()
        || (args.mode == "load"
            && (args.clients == 0
                || args.clients.saturating_add(args.dummies) > (u32::MAX as usize - 2)))
    {
        usage();
    }
    args
}

fn valid_settle_seconds(seconds: f64) -> bool {
    seconds.is_finite() && (0.0..=60.0).contains(&seconds)
}

fn dummy_targets(dummies: usize) -> impl Iterator<Item = String> {
    (0..dummies).step_by(25).map(move |start| {
        (start..(start + 25).min(dummies))
            .map(|i| format!("LoadDummy{i}"))
            .collect::<Vec<_>>()
            .join(".")
    })
}

fn connections_recovered(active: Option<u64>, initial: Option<u64>) -> bool {
    active
        .zip(initial)
        .is_some_and(|(active, initial)| active <= initial)
}

fn load_fixture_settings(voice: bool) -> String {
    let mut settings =
        "[idle]\nidle_mode_enabled = false\n\n[roles]\nlate_join_time = 3600\n".to_owned();
    if voice {
        // PreGameLobby voice is only valid until the lobby starts the round.
        settings.push_str("\n[lobby]\nwaiting_time = 3600\n");
    }
    settings
}

fn runtime_settings(
    mode: Option<&str>,
    workers: Option<usize>,
    rapier: Option<usize>,
    physics_min_queries: Option<usize>,
    motor_min_players: Option<usize>,
) -> Result<String, &'static str> {
    if mode.is_none()
        && workers.is_none()
        && rapier.is_none()
        && physics_min_queries.is_none()
        && motor_min_players.is_none()
    {
        return Ok(String::new());
    }
    let mode = mode.unwrap_or("sequential");
    if !matches!(mode, "sequential" | "fixed" | "auto" | "bounded_hybrid")
        || workers.unwrap_or(0) > 64
        || rapier.unwrap_or(0) > 64
        || physics_min_queries.unwrap_or(0) > 128
        || motor_min_players.unwrap_or(0) > 128
    {
        return Err("invalid runtime settings");
    }
    Ok(format!(
        "\n[runtime]\nmode = \"{mode}\"\nworkers = {}\nrapier_workers = {}\nphysics_min_queries = {}\nmotor_min_players = {}\n",
        workers.unwrap_or(0),
        rapier.unwrap_or(0),
        physics_min_queries.unwrap_or(0),
        motor_min_players.unwrap_or(0)
    ))
}

fn load_data(data: &std::path::Path) -> (sl_proto::Schema, sl_proto::Templates) {
    let schema = sl_proto::Schema::load(&data.join("schema/schema.json"))
        .unwrap_or_else(|e| panic!("schema: {e} (run tools/schema-extract)"));
    let templates = sl_proto::Templates::load(&schema, &data.join("world/identities.json"))
        .unwrap_or_else(|e| panic!("templates: {e} (run tools/asset-extract)"));
    (schema, templates)
}

/// Allow work started inside the load window its full, independently bounded deadline.
fn operation_deadline(start: Instant, load_end: Instant, budget: Duration) -> Option<Instant> {
    (start < load_end)
        .then(|| start.checked_add(budget))
        .flatten()
}

fn write_report(
    dir: &Option<PathBuf>,
    name: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    let Some(dir) = dir else { return Ok(()) };
    std::fs::create_dir_all(dir).map_err(|e| format!("report directory: {e}"))?;
    let path = dir.join(format!("{name}.json"));
    let text =
        serde_json::to_string_pretty(value).map_err(|e| format!("report serialization: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("report write failed: {e}"))?;
    eprintln!("report: {}", path.display());
    Ok(())
}

fn main() {
    let args = parse_args();
    match args.mode.as_str() {
        "run" => {
            if args.files.is_empty() {
                usage();
            }
            let mut failed = 0;
            for file in &args.files {
                let scenario = Scenario::load(file).unwrap_or_else(|e| panic!("{e}"));
                eprintln!("=== {} (seed {}) ===", scenario.name, scenario.seed);
                let report = sl_bot::scenario::run(&scenario, &args.data, args.binary.clone());
                for step in &report.steps {
                    eprintln!(
                        "  [{}] {} {} ({} ms, {} attempts){}",
                        if step.ok { "ok" } else { "FAIL" },
                        step.index,
                        step.action,
                        step.millis,
                        step.attempts,
                        step.error
                            .as_ref()
                            .map(|e| format!(": {e}"))
                            .unwrap_or_default()
                    );
                }
                if let Err(error) = write_report(
                    &args.report,
                    &file.file_stem().unwrap().to_string_lossy(),
                    &report.to_json(),
                ) {
                    eprintln!("{error}");
                    failed += 1;
                }
                if report.ok {
                    eprintln!("PASS {} ({} ms)", scenario.name, report.millis);
                } else {
                    eprintln!("FAIL {} ({} ms)", scenario.name, report.millis);
                    failed += 1;
                }
            }
            std::process::exit(if failed == 0 { 0 } else { 1 });
        }
        "join" => {
            let (schema, templates) = load_data(&args.data);
            let server = if args.server_addr.is_none() {
                let mut options = ServerOptions::new(&args.data);
                options.seed = args.seed;
                options.binary = args.binary.clone();
                Some(TestServer::start(options).unwrap_or_else(|e| panic!("{e}")))
            } else {
                None
            };
            let addr = match (&server, &args.server_addr) {
                (Some(s), _) => s.addr,
                (None, Some(a)) => a.parse().unwrap_or_else(|e| panic!("--server: {e}")),
                _ => usage(),
            };
            let mut bot = Bot::connect(addr, schema, templates, Duration::from_secs(40))
                .unwrap_or_else(|e| panic!("{e}"));
            bot.wait_joined(Duration::from_secs(60))
                .unwrap_or_else(|e| panic!("{e}"));
            let _ = bot.set_nick(&args.nick);
            eprintln!(
                "joined: net id {}, player id {:?}, {} objects, seed {:?}",
                bot.net_id,
                bot.player_id,
                bot.world.objects.len(),
                bot.world.seed
            );
            let deadline = Instant::now() + Duration::from_secs_f64(args.seconds);
            while Instant::now() < deadline && bot.disconnected.is_none() {
                bot.poll().unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
            eprintln!(
                "after {} s: role {:?}, health {:?}, {} events, disconnected {:?}",
                args.seconds,
                bot.role.as_ref().map(|r| r.role),
                bot.health(),
                bot.events.len(),
                bot.disconnected
            );
            bot.disconnect();
            if let Some(server) = server {
                server.stop().unwrap_or_else(|e| panic!("{e}"));
            }
        }
        "load" => {
            let (schema, templates) = load_data(&args.data);
            let pickup_item = sl_game::inventory::item::MEDKIT;
            let pickup_action = (args.pickup_waves > 0).then(|| {
                let name = schema
                    .enum_name("ItemType", i64::from(pickup_item))
                    .expect("Medkit in the local schema");
                format!("{}_(ANY)", name.replace(' ', "_"))
            });
            let mut options = ServerOptions::new(&args.data);
            options.seed = args.seed;
            options.slots = (args.clients + args.dummies + 2) as u32;
            options.tickrate = args.tickrate;
            options.binary = args.binary.clone();
            if args.dummy_follow {
                options.ra_password = Some("SLBotLocalFixture2026".to_owned());
            }
            options.settings = load_fixture_settings(args.voice_speakers > 0);
            let runtime_toml = runtime_settings(
                args.runtime_mode.as_deref(),
                args.runtime_workers,
                args.rapier_workers,
                args.physics_min_queries,
                args.motor_min_players,
            )
            .unwrap_or_else(|_| usage());
            options.settings.push_str(&runtime_toml);
            if args.phase_aware_cpu {
                if runtime_toml.is_empty() {
                    options.settings.push_str("\n[runtime]\n");
                }
                options.settings.push_str("phase_aware_cpu = true\n");
            }
            let metrics_addr = if args.metrics {
                let listener = std::net::TcpListener::bind("127.0.0.1:0")
                    .unwrap_or_else(|e| panic!("metrics port: {e}"));
                let addr = listener
                    .local_addr()
                    .unwrap_or_else(|e| panic!("metrics address: {e}"));
                drop(listener);
                options.settings.push_str(&format!(
                    "\n[metrics]\nenabled = true\nreport_interval = 0\nprometheus_bind = \"{addr}\"\n"
                ));
                Some(addr)
            } else {
                None
            };
            let mut server = TestServer::start(options).unwrap_or_else(|e| panic!("{e}"));
            let started = Instant::now();
            let mut metric_errors = 0usize;
            let mut samples = std::collections::VecDeque::new();
            let mut discarded_samples = 0usize;
            let mut sample = |elapsed_ms: u64| -> Option<sl_bot::metrics::Snapshot> {
                let addr = metrics_addr?;
                match sl_bot::metrics::scrape(addr, elapsed_ms) {
                    Ok(snapshot) => Some(snapshot),
                    Err(_) => {
                        metric_errors += 1;
                        None
                    }
                }
            };
            let baseline = metrics_addr.and_then(|_| {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    if let Some(s) = sample(started.elapsed().as_millis() as u64) {
                        break Some(s);
                    }
                    if Instant::now() >= deadline {
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            // The join phase gets its own budget (each client up to ~6 s); the requested
            // --seconds governs the steady-state phase after the round starts.
            let join_deadline = started + Duration::from_secs(30 + 8 * args.clients as u64);
            let mut bots: Vec<Bot> = Vec::new();
            let mut joins = 0usize;
            let mut failures = 0usize;
            let mut reconnects = 0usize;
            let mut poll_errors = 0usize;
            let mut retired_duplicate_spawns = 0u64;
            let mut retired_traffic = sl_bot::bot::TrafficCounts::default();
            // Join all clients.
            for i in 0..args.clients {
                if Instant::now() > join_deadline {
                    eprintln!("join budget exhausted at client {i}");
                    failures += args.clients - i;
                    break;
                }
                let local = if args.distinct_loopback {
                    std::net::SocketAddr::from(([127, 0, 0, (i + 2) as u8], 0))
                } else {
                    std::net::SocketAddr::from(([127, 0, 0, 1], 0))
                };
                match Bot::connect_with_local(
                    server.addr,
                    local,
                    schema.clone(),
                    templates.clone(),
                    Duration::from_secs(15),
                    || {
                        for bot in &mut bots {
                            bot.poll()?;
                        }
                        Ok(())
                    },
                )
                .and_then(|mut b| {
                    b.wait_joined_with(Duration::from_secs(20), || {
                        for bot in &mut bots {
                            bot.poll()?;
                        }
                        Ok(())
                    })?;
                    let _ = b.set_nick(&format!("LoadBot{i}"));
                    Ok(b)
                }) {
                    Ok(bot) => {
                        bots.push(bot);
                        joins += 1;
                    }
                    Err(e) => {
                        eprintln!("client {i} failed to join: {e}");
                        failures += 1;
                    }
                }
                // Keep the already joined clients alive while the rest connect.
                for bot in &mut bots {
                    if bot.poll().is_err() {
                        poll_errors += 1;
                    }
                }
            }
            if args.dummy_follow {
                let bot = bots
                    .first_mut()
                    .expect("dummy-follow requires one joined bot");
                bot.password_login("SLBotLocalFixture2026")
                    .expect("start local RA login");
                assert!(
                    bot.wait_until(Duration::from_secs(15), |bot| bot.ra_granted)
                        .expect("poll local RA login"),
                    "local RA login was not granted"
                );
            }
            for i in 0..args.dummies {
                server
                    .console(&format!("/dummies spawn LoadDummy{i}"))
                    .expect("send dummy spawn command");
            }
            if args.voice_speakers == 0 {
                if args.dummies > 0 {
                    server
                        .console("/roundlock enable")
                        .expect("lock the fixture round");
                }
                server.console("forcestart").unwrap();
                if args.dummies > 0 {
                    for targets in dummy_targets(args.dummies) {
                        server
                            .console(&format!("/forceclass {targets} ClassD"))
                            .expect("send dummy role command");
                    }
                    if let Some(id) = bots.first().and_then(|bot| bot.player_id) {
                        server
                            .console(&format!("/forceclass {id} ClassD"))
                            .expect("send bot role command");
                        if args.dummy_follow {
                            for targets in dummy_targets(args.dummies) {
                                server
                                    .console(&format!("/executeas {id} dummies follow {targets}"))
                                    .expect("send dummy follow command");
                            }
                        }
                    }
                }
            }
            eprintln!(
                "{joins}/{} clients joined, {}",
                args.clients,
                if args.voice_speakers == 0 {
                    "round started"
                } else {
                    "lobby voice"
                }
            );
            let settle_until = Instant::now() + Duration::from_secs_f64(args.settle_seconds);
            while Instant::now() < settle_until {
                for bot in &mut bots {
                    if let Err(e) = bot.poll() {
                        eprintln!("settle poll: {e}");
                        poll_errors += 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let load_start = sample(started.elapsed().as_millis() as u64);
            let deadline = Instant::now() + Duration::from_secs_f64(args.seconds);
            let objects_at_start = bots.first().map(|b| b.world.objects.len()).unwrap_or(0);
            let mut role_changes = 0usize;
            let mut activity_at = Instant::now() + Duration::from_secs(4);
            let activity_roles = ["Scientist", "FacilityGuard", "ClassD"];
            let mut churn_at = Instant::now() + Duration::from_secs(8);
            let mut restarts = 0usize;
            let mut sample_at = Instant::now() + Duration::from_secs(1);
            let mut restart_at = Instant::now() + Duration::from_secs(10);
            let mut voice_at = Instant::now();
            let mut voice_waves = 0u32;
            let mut movement_at = Instant::now();
            let mut movement_wave = 0i16;
            let mut pickup_wave_at = Instant::now();
            let mut pickup_waves_sent = 0;
            while Instant::now() < deadline {
                for bot in &mut bots {
                    if let Err(e) = bot.poll() {
                        eprintln!("poll: {e}");
                        poll_errors += 1;
                    }
                }
                if let Some(action) = &pickup_action
                    && pickup_waves_sent < args.pickup_waves
                    && Instant::now() >= pickup_wave_at
                {
                    for targets in dummy_targets(args.dummies) {
                        server
                            .console(&format!("/give {targets} {}", pickup_item))
                            .expect("give test pickups");
                        server
                            .console(&format!("/dummies action {targets} {action} Drop"))
                            .expect("drop test pickups");
                    }
                    pickup_waves_sent += 1;
                    pickup_wave_at = Instant::now() + Duration::from_millis(400);
                }
                if args.dummy_follow && Instant::now() >= movement_at {
                    movement_at = Instant::now() + Duration::from_millis(100);
                    if let Some(bot) = bots.first_mut()
                        && let Some(mut position) = bot.role.as_ref().and_then(|role| role.position)
                    {
                        let phase = movement_wave % 40;
                        let offset = if phase < 20 { phase } else { 40 - phase };
                        position.x = position.x.saturating_add(offset * 16);
                        bot.send_fpc(&sl_game::fpc::SyncData {
                            movement_state: sl_game::motor::state::WALKING,
                            position: Some(position),
                            rotation: Some((0, 0)),
                            custom: false,
                        });
                        movement_wave = (movement_wave + 1) % 40;
                    }
                }
                if args.voice_speakers > 0 && Instant::now() >= voice_at {
                    voice_at = Instant::now() + Duration::from_millis(100);
                    for bot in bots.iter_mut().take(args.voice_speakers) {
                        if !bot.send_lobby_voice(voice_waves) {
                            failures += 1;
                        }
                    }
                    voice_waves += 1;
                }
                if metrics_addr.is_some() && Instant::now() >= sample_at {
                    sample_at = Instant::now() + Duration::from_secs(1);
                    if let Some(snapshot) = sample(started.elapsed().as_millis() as u64) {
                        if samples.len() == 4096 {
                            samples.pop_front();
                            discarded_samples += 1;
                        }
                        samples.push_back(snapshot);
                    }
                }
                // A round restart under load: every bot must survive the scene reload and
                // receive a fresh player object on the same connection.
                if args.restart
                    && Instant::now() >= restart_at
                    && let Some(reload_deadline) =
                        operation_deadline(Instant::now(), deadline, Duration::from_secs(30))
                {
                    restart_at = Instant::now() + Duration::from_secs(15);
                    let old_ids: Vec<u32> = bots.iter().map(|b| b.net_id).collect();
                    if server.console("roundrestart").is_ok() {
                        let mut reloaded = false;
                        while Instant::now() < reload_deadline {
                            for bot in &mut bots {
                                if bot.poll().is_err() {
                                    poll_errors += 1;
                                }
                            }
                            reloaded = !bots.is_empty()
                                && bots.iter().enumerate().all(|(i, b)| {
                                    b.net_id != 0
                                        && b.net_id != old_ids[i]
                                        && b.world.spawn_finished
                                });
                            if reloaded {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        if reloaded {
                            restarts += 1;
                        } else {
                            eprintln!("round restart did not complete for every bot");
                            failures += 1;
                        }
                    } else {
                        failures += 1;
                    }
                }
                // Bounded role-change activity: cycle one bot's role every few seconds.
                if args.voice_speakers == 0
                    && args.dummies == 0
                    && Instant::now() >= activity_at
                    && !bots.is_empty()
                {
                    activity_at = Instant::now() + Duration::from_secs(4);
                    let bot = &bots[role_changes % bots.len()];
                    if let Some(id) = bot.player_id {
                        let role = activity_roles[role_changes % activity_roles.len()];
                        if server.console(&format!("/forceclass {id} {role}")).is_ok() {
                            role_changes += 1;
                        } else {
                            failures += 1;
                        }
                    }
                }
                if args.churn
                    && Instant::now() >= churn_at
                    && !bots.is_empty()
                    && let Some(reconnect_deadline) =
                        operation_deadline(Instant::now(), deadline, Duration::from_secs(20))
                {
                    // One reconnect per cycle: drop the last client and rejoin it. The
                    // reconnect handshake gets its own deadline, then normal polling resumes.
                    churn_at = Instant::now() + Duration::from_secs(8);
                    let mut old = bots.pop().unwrap();
                    retired_duplicate_spawns =
                        retired_duplicate_spawns.saturating_add(old.world.duplicate_spawns);
                    retired_traffic.add(old.traffic);
                    let local = old
                        .host
                        .local_addr()
                        .map(|addr| std::net::SocketAddr::new(addr.ip(), 0))
                        .unwrap_or_else(|_| std::net::SocketAddr::from(([127, 0, 0, 1], 0)));
                    old.disconnect();
                    match Bot::connect_with_local(
                        server.addr,
                        local,
                        schema.clone(),
                        templates.clone(),
                        Duration::from_secs(10),
                        || {
                            for bot in &mut bots {
                                bot.poll()?;
                            }
                            Ok(())
                        },
                    ) {
                        Ok(mut b) => {
                            // Poll the joined bots while the new one handshakes.
                            let mut joined = false;
                            while Instant::now() < reconnect_deadline {
                                if b.poll().is_err() {
                                    poll_errors += 1;
                                    break;
                                }
                                for bot in &mut bots {
                                    if bot.poll().is_err() {
                                        poll_errors += 1;
                                    }
                                }
                                if b.net_id != 0 && b.world.spawn_finished && b.player_id.is_some()
                                {
                                    joined = true;
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(10));
                            }
                            if joined {
                                bots.push(b);
                                reconnects += 1;
                            } else {
                                eprintln!("reconnect handshake timed out");
                                retired_traffic.add(b.traffic);
                                retired_duplicate_spawns = retired_duplicate_spawns
                                    .saturating_add(b.world.duplicate_spawns);
                                b.disconnect();
                                failures += 1;
                            }
                        }
                        Err(e) => {
                            eprintln!("reconnect failed: {e}");
                            failures += 1;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if args.voice_speakers > 0 {
                let drain = Instant::now() + Duration::from_secs(2);
                while Instant::now() < drain {
                    for bot in &mut bots {
                        if bot.poll().is_err() {
                            poll_errors += 1;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            let mut voice_missing = 0usize;
            let mut voice_unexpected = 0usize;
            let speaker_ids: Vec<_> = bots
                .iter()
                .take(args.voice_speakers)
                .filter_map(|bot| bot.player_id)
                .collect();
            for bot in &bots {
                for &speaker in &speaker_ids {
                    if Some(speaker) != bot.player_id {
                        for seq in 0..voice_waves {
                            if !bot.voice_frames.contains(&(speaker, seq)) {
                                voice_missing += 1;
                            }
                        }
                    }
                }
                voice_unexpected += bot
                    .voice_frames
                    .iter()
                    .filter(|(speaker, seq)| {
                        Some(*speaker) == bot.player_id
                            || !speaker_ids.contains(speaker)
                            || *seq >= voice_waves
                    })
                    .count();
            }
            let voice_duplicates: u64 = bots.iter().map(|bot| bot.voice_duplicates).sum();
            let voice_overflow: u64 = bots.iter().map(|bot| bot.voice_overflow).sum();
            let voice_received: usize = bots.iter().map(|bot| bot.voice_frames.len()).sum();
            let voice_expected =
                voice_waves as usize * args.voice_speakers * bots.len().saturating_sub(1);
            let mut preauth_reasons = std::collections::BTreeMap::<u8, u64>::new();
            for bot in &bots {
                for (&reason, &count) in &bot.preauth_reasons {
                    *preauth_reasons.entry(reason).or_default() += count;
                }
            }
            let alive = bots.iter().filter(|b| b.disconnected.is_none()).count();
            let unexpected: Vec<String> =
                bots.iter().filter_map(|b| b.disconnected.clone()).collect();
            let roles = bots
                .iter()
                .filter(|b| b.role.as_ref().is_some_and(|r| r.role >= 0))
                .count();
            let objects = bots.first().map(|b| b.world.objects.len()).unwrap_or(0);
            // Session/object leak heuristics: every bot still sees a sane object count, and
            // the first bot's count did not grow without bound over the run.
            let object_growth = objects as i64 - objects_at_start as i64;
            let duplicate_spawns = bots.iter().fold(retired_duplicate_spawns, |total, bot| {
                total.saturating_add(bot.world.duplicate_spawns)
            });
            let stale_objects: usize = bots.iter().map(|b| b.world.stale_object_count()).sum();
            let mut traffic = retired_traffic;
            for bot in &bots {
                traffic.add(bot.traffic);
            }
            let load_end = sample(started.elapsed().as_millis() as u64);
            if args.pickup_waves > 0 {
                server
                    .console("/cleanup items")
                    .expect("remove test pickups");
                let recovery = Instant::now() + Duration::from_secs(3);
                while Instant::now() < recovery {
                    for bot in &mut bots {
                        if bot.poll().is_err() {
                            poll_errors += 1;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let histogram_intervals = ["frame", "game_tick", "net_poll", "net_send"]
                .into_iter()
                .filter_map(|name| {
                    let before = load_start.as_ref()?.histograms.get(name)?;
                    let after = load_end.as_ref()?.histograms.get(name)?;
                    sl_bot::metrics::interval(before, after).map(|p| (name, p))
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            for bot in &mut bots {
                bot.disconnect();
            }
            let recovery_started = Instant::now();
            let mut recovery_ms = None;
            let mut recovery_snapshot = None;
            if let (Some(_), Some(connections_before)) = (
                metrics_addr,
                baseline
                    .as_ref()
                    .and_then(|s| s.values.get("slrusted_active_connections"))
                    .copied(),
            ) {
                let recovery_deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < recovery_deadline {
                    if let Some(snapshot) = sample(started.elapsed().as_millis() as u64) {
                        let recovered = connections_recovered(
                            snapshot.values.get("slrusted_active_connections").copied(),
                            Some(connections_before),
                        );
                        recovery_snapshot = Some(snapshot);
                        if recovered {
                            recovery_ms = Some(recovery_started.elapsed().as_millis() as u64);
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            let voice_round_started =
                args.voice_speakers > 0 && server.log_text().contains("the round has started");
            let dummy_spawned = server
                .log_text()
                .matches("DUMMIES#A dummy has been spawned.")
                .count();
            let dropped_items: usize = server
                .log_text()
                .lines()
                .filter_map(|line| {
                    line.split_once("DUMMIES#Action requested on ")?
                        .1
                        .split_whitespace()
                        .next()?
                        .parse::<usize>()
                        .ok()
                })
                .sum();
            let stop_error = server.stop().err();
            let failed = failures > 0
                || poll_errors > 0
                || !unexpected.is_empty()
                || alive != args.clients
                || duplicate_spawns > 0
                || stale_objects > 0
                || traffic.undecodable > 0
                || voice_missing > 0
                || voice_unexpected > 0
                || voice_duplicates > 0
                || voice_overflow > 0
                || (args.voice_speakers > 0 && voice_waves == 0)
                || (args.dummies > 0 && (dummy_spawned != args.dummies || roles == 0))
                || (args.pickup_waves > 0
                    && (pickup_waves_sent != args.pickup_waves
                        || dropped_items < args.dummies.saturating_mul(args.pickup_waves)))
                || voice_round_started
                || stop_error.is_some()
                || (args.metrics
                    && (baseline.is_none() || load_start.is_none() || load_end.is_none()));
            let metric_report = args.metrics.then(|| {
                serde_json::json!({
                    "baseline": baseline, "load_start": load_start, "load_end": load_end,
                    "interval_histograms": histogram_intervals, "samples": samples,
                    "discarded_old_samples": discarded_samples, "scrape_errors": metric_errors,
                    "recovery_ms": recovery_ms, "recovery_basis": "active_connections", "recovery_snapshot": recovery_snapshot,
                })
            });
            let report = serde_json::json!({
                "ok": !failed,
                "profile": args.profile,
                "clients": args.clients,
                "voice": {"speakers": args.voice_speakers, "waves": voice_waves,
                    "expected": voice_expected, "received": voice_received,
                    "missing": voice_missing, "unexpected": voice_unexpected,
                    "duplicates": voice_duplicates, "overflow": voice_overflow,
                    "round_started": voice_round_started},
                "tickrate": args.tickrate,
                "runtime_mode": args.runtime_mode,
                "runtime_workers": args.runtime_workers,
                "rapier_workers": args.rapier_workers,
                "physics_min_queries": args.physics_min_queries,
                "motor_min_players": args.motor_min_players,
                "phase_aware_cpu": args.phase_aware_cpu,
                "dummies_requested": args.dummies,
                "dummies_spawned": dummy_spawned,
                "dummy_follow_requested": args.dummy_follow,
                "pickup_waves_sent": pickup_waves_sent,
                "dummy_drop_actions": dropped_items,
                "seconds": args.seconds,
                "settle_seconds": args.settle_seconds,
                "seed": args.seed,
                "churn": args.churn,
                "distinct_loopback": args.distinct_loopback,
                "joins": joins,
                "preauth_reasons_active_bots": preauth_reasons,
                "reconnects": reconnects,
                "role_change_requests": role_changes,
                "round_restarts": restarts,
                "alive_at_end": alive,
                "with_role": roles,
                "objects_seen": objects,
                "objects_at_start": objects_at_start,
                "object_growth": object_growth,
                "failures": failures,
                "poll_errors": poll_errors,
                "duplicate_spawns": duplicate_spawns,
                "stale_objects": stale_objects,
                "bot_observed_messages": traffic,
                "unexpected_disconnects": unexpected,
                "duration_ms": started.elapsed().as_millis() as u64,
                "server_stopped": stop_error.is_none(),
                "metrics": metric_report,
            });
            eprintln!(
                "load: {alive}/{} connected, {reconnects} reconnects, {restarts} restarts, {failures} failures, {poll_errors} poll errors",
                args.clients
            );
            eprintln!(
                "tick histogram upper bounds: {}",
                report["metrics"]["interval_histograms"]
            );
            let report_error =
                write_report(&args.report, &format!("load-{}", args.clients), &report).err();
            if let Some(error) = &report_error {
                eprintln!("{error}");
            }
            if let Some(error) = &stop_error {
                eprintln!("server cleanup failed: {error}");
            }
            if failed || report_error.is_some() {
                std::process::exit(1);
            }
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dummy_batches_cover_every_target_once() {
        let batches: Vec<_> = dummy_targets(51).collect();
        assert_eq!(batches.len(), 3);
        assert_eq!(
            batches
                .iter()
                .flat_map(|group| group.split('.'))
                .collect::<Vec<_>>(),
            (0..51).map(|i| format!("LoadDummy{i}")).collect::<Vec<_>>()
        );
    }

    #[test]
    fn runtime_fixture_settings_are_explicit_and_bounded() {
        assert_eq!(runtime_settings(None, None, None, None, None).unwrap(), "");
        let text =
            runtime_settings(Some("bounded_hybrid"), Some(3), Some(1), Some(16), Some(16)).unwrap();
        let config: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(config["runtime"]["mode"].as_str(), Some("bounded_hybrid"));
        assert_eq!(config["runtime"]["workers"].as_integer(), Some(3));
        assert_eq!(
            config["runtime"]["physics_min_queries"].as_integer(),
            Some(16)
        );
        assert_eq!(
            config["runtime"]["motor_min_players"].as_integer(),
            Some(16)
        );
        assert!(runtime_settings(Some("fixed\"\nmalicious=1"), None, None, None, None).is_err());
        assert!(runtime_settings(Some("auto"), Some(65), None, None, None).is_err());
    }

    #[test]
    fn settling_window_is_finite_and_bounded() {
        assert!(valid_settle_seconds(0.0));
        assert!(valid_settle_seconds(60.0));
        assert!(!valid_settle_seconds(-0.1));
        assert!(!valid_settle_seconds(60.1));
        assert!(!valid_settle_seconds(f64::NAN));
    }

    #[test]
    fn recovery_tracks_network_connections_instead_of_the_local_host() {
        assert!(connections_recovered(Some(0), Some(0)));
        assert!(!connections_recovered(Some(1), Some(0)));
        assert!(!connections_recovered(None, Some(0)));
        assert!(!connections_recovered(Some(0), None));
    }

    #[test]
    fn voice_load_keeps_the_lobby_open() {
        let voice: toml::Value = toml::from_str(&load_fixture_settings(true)).unwrap();
        assert_eq!(voice["lobby"]["waiting_time"].as_integer(), Some(3600));
        let normal: toml::Value = toml::from_str(&load_fixture_settings(false)).unwrap();
        assert!(normal.get("lobby").is_none());
        let mut round = sl_game::round::Round::new(3600, 102);
        for second in 0..90 {
            round.update(second as f64, 100);
        }
        assert!(!round.started());
        let mut old = sl_game::round::Round::new(20, 102);
        for second in 0..90 {
            old.update(second as f64, 100);
        }
        assert!(old.started());
    }

    #[test]
    fn operation_near_end_gets_time_to_finish_but_no_new_work_starts_afterwards() {
        let now = Instant::now();
        let load_end = now + Duration::from_millis(1);
        let allowed = Duration::from_secs(20);
        assert_eq!(
            operation_deadline(now, load_end, allowed),
            Some(now + allowed)
        );
        assert_eq!(operation_deadline(load_end, load_end, allowed), None);
    }
}
