//! The Remote Admin commands ported with the final integration pass: `setconfig`,
//! `remoteconsole`, the `elevator` group, `stare`, `096state` and `scp3114history`, through the
//! dispatcher. Needs the extracted data for the SCP fixtures (skipped otherwise).

// Strict fixture mode (REV-0601): a missing fixture must fail instead of
// reporting a silent PASS; the default developer run still records the skip.
macro_rules! strict_fixture_missing {
    () => {{
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing fixture under SLRUSTED_STRICT_FIXTURES=1"
        );
        eprintln!("skipped: missing fixture");
    }};
}
mod scp_fixtures;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use mirror_proto::{Message, NetworkReader, unbatch, unpack};
use sl_admin::permissions::{PermissionsHandler, perm};
use sl_console::query::{ClientFlags, QueryClientId};
use sl_game::admin::{
    self, Ctx, HandlerKind, Handlers, QuerySender, Requests, Sender, ServerInfo, ServerRoles,
};
use sl_game::auth::{AuthSettings, Authentication};
use sl_game::doors::Doors;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::subroutines::{SUBROUTINE_MESSAGE, SubroutineMessage};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

struct Fixture {
    handlers: Handlers,
    info: ServerInfo,
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    doors: Doors,
    auth: Authentication,
    roles: ServerRoles,
    data: sl_admin::AdminData,
    join_order: Vec<ConnectionId>,
    schema: Arc<sl_proto::Schema>,
    requests: Requests,
    roles_data: Vec<HumanRoleData>,
}

fn fixture() -> Option<Fixture> {
    let root = scp_fixtures::root();
    let names = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
    ];
    let paths: Vec<_> = names.iter().map(|n| root.join(n)).collect();
    if paths.iter().any(|p| !p.exists()) {
        scp_fixtures::missing("extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles_data: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let spawnpoints = RoleSpawnpoints::new(&roles_data, &facility, &mut rand::thread_rng());
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        spawnpoints,
        Waypoints::default(),
        None,
        20,
    );
    let mut roles = ServerRoles::default();
    let mut join_order = Vec::new();
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        server.set_ready(conn);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap();
        session.on_player_added(conn);
        session.set_nickname(conn, format!("Player{conn}"));
        roles.on_player_added(conn);
        join_order.push(conn);
    }
    // The console has every permission; player 2 has none.
    let p1 = roles.get_mut(1).unwrap();
    p1.permissions = perm::PLAYERS_MANAGEMENT | perm::FORCECLASS_SELF;
    p1.remote_admin = true;
    let p2 = roles.get_mut(2).unwrap();
    p2.permissions = 0;
    p2.remote_admin = true;
    let mut f = Fixture {
        handlers: Handlers::new(),
        info: ServerInfo::default(),
        session,
        players,
        world,
        server,
        doors: Doors::new(schema.clone()),
        auth: Authentication::new(AuthSettings::default(), None),
        roles,
        data: sl_admin::AdminData::in_memory(),
        join_order,
        schema,
        requests: Requests::default(),
        roles_data,
    };
    f.set_role(1, role::FACILITY_GUARD);
    f.set_role(2, role::SPECTATOR);
    Some(f)
}

impl Fixture {
    fn update_gameplay(&mut self, now: f64) {
        self.session
            .update(&self.players, &mut self.world, &mut self.server, &[], now);
    }

    fn dummy_action(&mut self, conn: ConnectionId, group: &str, action: &str, now: f64) {
        let player_id = self.players.get(conn).unwrap().player_id;
        let command = format!("dummy action {player_id} {group} {action}");
        let response = self.run(&Sender::Console, &command, now).unwrap();
        assert_eq!(response, "Action requested on 1 dummy!", "{command}");
    }

    fn set_role(&mut self, conn: ConnectionId, r: i8) {
        self.session.set_role(
            conn,
            r,
            &self.players,
            &mut self.world,
            &mut self.server,
            0.5,
            &mut rand::thread_rng(),
        );
    }

    fn run(&mut self, sender: &Sender, query: &str, now: f64) -> Option<String> {
        let mut ctx = Ctx {
            handlers: &self.handlers,
            handler: HandlerKind::RemoteAdmin,
            invoked_as: String::new(),
            info: &self.info,
            session: &mut self.session,
            players: &mut self.players,
            world: &mut self.world,
            server: &mut self.server,
            doors: &mut self.doors,
            auth: &mut self.auth,
            roles: &mut self.roles,
            data: &mut self.data,
            join_order: &self.join_order,
            schema: &self.schema,
            now,
            utc: chrono::Utc::now(),
            requests: &mut self.requests,
            query: None,
        };
        admin::execute_command(&mut ctx, sender, query)
    }

    fn console(&mut self, line: &str) -> Vec<String> {
        self.requests.logs.clear();
        let mut ctx = Ctx {
            handlers: &self.handlers,
            handler: HandlerKind::GameConsole,
            invoked_as: String::new(),
            info: &self.info,
            session: &mut self.session,
            players: &mut self.players,
            world: &mut self.world,
            server: &mut self.server,
            doors: &mut self.doors,
            auth: &mut self.auth,
            roles: &mut self.roles,
            data: &mut self.data,
            join_order: &self.join_order,
            schema: &self.schema,
            now: 1.0,
            utc: chrono::Utc::now(),
            requests: &mut self.requests,
            query: None,
        };
        admin::console_command_as(&mut ctx, line, &Sender::Console);
        self.requests
            .logs
            .iter()
            .map(|(text, _)| text.clone())
            .collect()
    }

    fn panel_request(&mut self, id: i32, data: &str) -> Option<String> {
        self.panel_request_from(&Sender::Console, id, data)
    }

    fn panel_request_from(&mut self, sender: &Sender, id: i32, data: &str) -> Option<String> {
        self.requests.logs.clear();
        let mut ctx = Ctx {
            handlers: &self.handlers,
            handler: HandlerKind::RemoteAdmin,
            invoked_as: String::new(),
            info: &self.info,
            session: &mut self.session,
            players: &mut self.players,
            world: &mut self.world,
            server: &mut self.server,
            doors: &mut self.doors,
            auth: &mut self.auth,
            roles: &mut self.roles,
            data: &mut self.data,
            join_order: &self.join_order,
            schema: &self.schema,
            now: 1.0,
            utc: chrono::Utc::now(),
            requests: &mut self.requests,
            query: None,
        };
        admin::comms::receive(&mut ctx, sender, id, data);
        self.requests.logs.last().map(|(text, _)| text.clone())
    }
}

#[test]
fn goto_uses_the_target_pivot_and_publishes_to_an_observer() {
    use sl_game::fpc::{FPC_POSITION, SyncData, read_player_id};
    use sl_game::waypoints::RelativePosition;

    const OVERRIDE: &str =
        "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage";

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.waypoints = Waypoints::from_net_ids(vec![(100, [0.0; 3])]);
    f.set_role(2, role::SCIENTIST);
    let ready = [(1, "one".into()), (2, "two".into())];
    let from = [1.0, 4.0, 1.0];
    let destination = [4.0, 2.0, 0.0];
    assert!(f.session.teleport(1, from, &mut f.server, 1.0));
    assert!(f.session.teleport(2, destination, &mut f.server, 1.0));
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 1.0);
    f.server.flush(1.0);
    while f.server.poll_transmit().is_some() {}

    let target_id = f.players.get(2).unwrap().player_id;
    let moved_id = f.players.get(1).unwrap().player_id;
    let reply = f
        .run(&Sender::Player(1), &format!("goto {target_id}"), 1.1)
        .unwrap();
    assert!(reply.contains("Done!"), "{reply}");
    assert_eq!(f.session.role(1).unwrap().position, destination);
    let expected = f.session.fpc_state(1).unwrap().position;
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 1.1);
    f.server.flush(1.1);

    let mut owner_position = None;
    let mut observer_position = None;
    while let Some(tx) = f.server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            let mut reader = NetworkReader::new(payload);
            if id == mirror_proto::message_id(OVERRIDE) {
                assert_eq!(tx.conn, 1);
                assert!(owner_position.is_none());
                owner_position = Some(RelativePosition::read(&mut reader).unwrap());
            }
            if tx.conn != 2 || id != mirror_proto::message_id(FPC_POSITION) {
                continue;
            }
            for _ in 0..reader.read_u16().unwrap() {
                let player_id = read_player_id(&mut reader).unwrap();
                let sync = SyncData::read(&mut reader).unwrap();
                if player_id == moved_id {
                    observer_position = sync.position;
                }
            }
        }
    }
    assert_eq!(owner_position, Some(expected));
    assert_eq!(observer_position, Some(expected));
}

#[test]
fn pb1_gift_alias_uses_the_authorized_seasonal_gameplay_path() {
    use sl_game::seasonal::{SeasonalData, holiday};

    let mut f = fixture().expect("required PB1 Remote Admin fixtures");
    let root = scp_fixtures::root();
    let templates = sl_proto::Templates::load(&f.schema, &root.join("world/identities.json"))
        .expect("required PB1 templates");
    f.session.reload_gameplay_config(SessionConfig {
        active_holiday: holiday::CHRISTMAS,
        ..SessionConfig::default()
    });
    f.session.set_seasonal_data(
        SeasonalData::load(&root.join("world/seasonal.json")).expect("required PB1 seasonal data"),
    );
    let spawned =
        f.session
            .spawn_holiday_objects(53845, &templates, &mut f.world, &mut f.server, 1.0);
    assert!(f.session.tree_net_id().is_some(), "{spawned:?}");
    f.set_role(2, role::SCP_939);
    let id = f.players.get(2).unwrap().player_id;
    let effect = "FocusedVision";

    let denied = f
        .run(&Sender::Player(1), &format!("gift {id}"), 1.0)
        .unwrap();
    assert!(
        denied.contains("Required permission: GivingItems"),
        "{denied}"
    );
    assert_eq!(f.session.effect_intensity(2, effect), 0);

    f.roles.get_mut(1).unwrap().permissions |= perm::GIVING_ITEMS;
    assert_eq!(
        f.run(
            &Sender::Player(1),
            &format!("gift {id} TemporaryFocus"),
            2.0
        )
        .as_deref(),
        Some("Named gift grants are not supported.")
    );
    assert_eq!(f.session.effect_intensity(2, effect), 0);

    // In this fixture TargetFinder has no round summary, and the fresh 939's
    // charge cooldown is inactive, leaving TemporaryFocus as the eligible gift.
    assert_eq!(
        f.run(&Sender::Player(1), &format!("addgift {id}"), 3.0)
            .as_deref(),
        Some("Gift granted!")
    );
    assert!(f.session.effect_intensity(2, effect) > 0);
}

#[test]
fn pb1_itemlist_uses_only_loaded_item_types_for_the_active_holiday() {
    use sl_game::inventory::{Inventories, ItemData};
    use sl_game::seasonal::holiday;

    let mut f = fixture().expect("required PB1 diagnostic fixtures");
    let root = scp_fixtures::root();
    let items = root.join("world/items.json");
    let catalog = sl_world::ItemDatabase::load(&items, root.join("schema/schema.json"))
        .expect("required PB1 item catalog");
    let data = ItemData::parse(&std::fs::read_to_string(items).expect("PB1 item templates"))
        .expect("decoded PB1 inventory data");
    f.session.set_inventories(Inventories::new(data));

    // The full prefab catalog must still be available to gameplay. The console
    // uses the loader's filtered/sorted keys, not this category catalog.
    let all: Vec<_> = (0..70).collect();
    let cases: [(i32, &[i32]); 3] = [
        (holiday::NONE, &[56, 57, 58, 59, 67, 69]),
        (holiday::CHRISTMAS, &[]),
        (holiday::HALLOWEEN, &[56, 57, 58, 59, 69]),
    ];
    for (active_holiday, excluded) in cases {
        let inventories = f.session.inventories_mut().unwrap();
        inventories.set_item_list_catalog(catalog.available(active_holiday).into_keys().collect());
        assert_eq!(inventories.item_types(), all);

        let logs = f.console("itemlist");
        assert_eq!(logs.len(), 1);
        let mut lines = logs[0].lines();
        assert_eq!(lines.next(), Some("<size=25>Item List:</size>"));
        let listed: Vec<i32> = lines
            .map(|line| {
                let (id, name) = line
                    .strip_prefix("ITEM#")
                    .and_then(|entry| entry.split_once(" : "))
                    .unwrap();
                assert_eq!(id.len(), 3);
                let id = id.parse().unwrap();
                assert_eq!(f.schema.enum_name("ItemType", i64::from(id)), Some(name));
                id
            })
            .collect();
        let expected: Vec<_> = all
            .iter()
            .copied()
            .filter(|id| !excluded.contains(id))
            .collect();
        assert_eq!(listed, expected, "holiday={active_holiday}");
    }
}

/// Load the extracted item prefabs needed by inventory-dependent dummy tests.
fn install_inventory_data(f: &mut Fixture) -> bool {
    use sl_game::inventory::{Inventories, ItemData};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let items_path = root.join("world/items.json");
    if !items_path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return false;
    }
    let identities_path = root.join("world/identities.json");
    let schema_path = root.join("schema/schema.json");
    let templates = sl_proto::Templates::load(&f.schema, &identities_path).unwrap();
    let database = sl_world::ItemDatabase::load(&items_path, &schema_path).unwrap();
    let items = ItemData::parse(&std::fs::read_to_string(&items_path).unwrap()).unwrap();
    f.session.set_inventories(Inventories::new(items));
    for (&id, entry) in &database.available(0) {
        if let Some(template) = entry
            .pickup
            .as_ref()
            .and_then(|p| p.asset_id)
            .and_then(|asset| templates.prefabs.get(&asset))
        {
            f.session
                .add_pickup_template(id, template.clone(), Some(entry.weight.kg()));
        }
    }
    true
}

#[test]
fn wave_list_and_forcepause_use_dispatcher_permissions_and_sync() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    for command in ["wave list", "wave forcepause ntf"] {
        let response = f.run(&Sender::Player(2), command, 1.0).unwrap();
        assert!(response.contains("RespawnEvents"), "{response}");
    }
    f.roles.get_mut(1).unwrap().permissions |= perm::RESPAWN_EVENTS;
    assert_eq!(
        f.run(&Sender::Player(1), "wv ls", 1.0).unwrap(),
        "These are all the existing waves:\n- NtfSpawnWave\n- ChaosSpawnWave\n- NtfMiniWave\n- ChaosMiniWave"
    );
    assert_eq!(
        f.run(&Sender::Console, "wave unknown", 1.0).unwrap(),
        "Unknown subcommand.\nUsage: wave [set/get/list/spawn] [<wave>] [[type] [value]] ."
    );
    assert_eq!(
        f.run(&Sender::Console, "wave forcepause unknown", 1.0)
            .unwrap(),
        "Specified wave not found"
    );
    assert_eq!(
        f.run(&Sender::Console, "wave forcepause ntf maybe", 1.0)
            .unwrap(),
        "Unable to parse boolean value of the pause status"
    );

    f.server.flush(1.0);
    while f.server.poll_transmit().is_some() {}
    assert_eq!(
        f.run(&Sender::Player(1), "wave pauseforce mtf true", 1.1)
            .unwrap(),
        "Wave NtfSpawnWave timer is now paused."
    );
    assert!(f.session.wave_force_paused(sl_game::respawn::Wave::Ntf));
    f.server.flush(1.1);
    let mut receivers = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        for message in mirror_proto::unbatch(&tx.data).unwrap().1 {
            let (id, payload) = mirror_proto::unpack(message).unwrap();
            if id == mirror_proto::message_id(sl_game::respawn::WAVE_UPDATE) {
                let mut reader = mirror_proto::NetworkReader::new(payload);
                if reader.read_i32().unwrap() == sl_game::respawn::Wave::Ntf as i32
                    && reader.read_u8().unwrap() == sl_game::respawn::UPDATE_NONE
                    && reader.read_bool().unwrap()
                {
                    receivers.push(tx.conn);
                }
            }
        }
    }
    receivers.sort_unstable();
    assert_eq!(receivers, [1, 2]);
    assert_eq!(
        f.run(&Sender::Console, "wave forcepause ntf", 2.0).unwrap(),
        "Wave NtfSpawnWave timer is no longer paused."
    );
    assert!(!f.session.wave_force_paused(sl_game::respawn::Wave::Ntf));
}

#[test]
fn dummies_use_real_player_identities_and_can_be_targeted_and_destroyed() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let refused = f
        .run(&Sender::Player(2), "dummy spawn forbidden", 1.0)
        .unwrap();
    assert!(refused.contains("FacilityManagement"));
    assert!(f.players.dummies().is_empty());

    f.server.flush(1.0);
    while f.server.poll_transmit().is_some() {}
    assert_eq!(
        f.run(&Sender::Console, "dummy create Тест манекен", 1.1)
            .unwrap(),
        "A dummy has been spawned."
    );
    let dummy = f.players.dummies()[0];
    let handle = f.players.get(dummy).unwrap();
    assert!(!f.server.is_ready(dummy));
    assert_eq!(f.world.player(dummy), Some(handle.net_id));
    assert_eq!(f.auth.user_id(dummy), Some(sl_game::auth::DUMMY_USER_ID));
    assert_eq!(f.session.nickname(dummy), Some("Тест манекен"));
    let panel = f
        .panel_request(admin::comms::id::PLAYER_LIST, "0 0 0")
        .unwrap();
    assert!(panel.contains("Тест манекен"), "{panel}");
    assert!(panel.contains("<color=#fcba03>💻</color>"), "{panel}");
    assert_eq!(
        f.roles
            .get(dummy)
            .unwrap()
            .group
            .as_ref()
            .unwrap()
            .required_kick_power,
        u8::MAX
    );
    let host = f.players.host().unwrap();
    assert_eq!(
        f.world.get(handle.net_id).unwrap().asset_id,
        f.world.get(host.net_id).unwrap().asset_id
    );
    f.players.update(&mut f.world, 1.2).unwrap();
    let object = f.world.get(handle.net_id).unwrap();
    let id = f
        .players
        .factory
        .get(
            object,
            "CentralAuth.PlayerAuthenticationManager",
            "SyncedUserId",
        )
        .unwrap();
    assert_eq!(
        mirror_proto::NetworkReader::new(id)
            .read_string()
            .unwrap()
            .as_deref(),
        Some(sl_game::auth::DUMMY_USER_ID)
    );

    f.server.flush(1.2);
    let mut seen = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        for message in mirror_proto::unbatch(&tx.data).unwrap().1 {
            if let Ok(Some(mirror_proto::Message::Spawn(spawn))) =
                mirror_proto::Message::decode(message)
                && spawn.net_id == handle.net_id
            {
                assert!(!spawn.is_owner && !spawn.is_local_player);
                seen.push(tx.conn);
            }
        }
    }
    seen.sort_unstable();
    assert_eq!(seen, [1, 2]);
    let list = f.run(&Sender::Console, "players", 1.3).unwrap();
    assert!(!list.contains("Тест манекен"));

    let force = format!("forcerole {} Scientist", handle.player_id);
    let response = f.run(&Sender::Console, &force, 1.4).unwrap();
    assert!(response.contains("Changed role of 1 player"), "{response}");
    assert_eq!(f.session.role(dummy).unwrap().role, role::SCIENTIST);
    assert_eq!(
        f.run(&Sender::Console, "dummy destroy @\"Тест манекен\".", 1.5)
            .unwrap(),
        "Done! The request affected 1 dummy!"
    );
    assert!(f.players.get(dummy).is_none());
    assert!(f.session.role(dummy).is_none());
    assert!(f.world.get(handle.net_id).is_none());
    assert!(f.players.get(1).is_some());
}

#[test]
fn dummy_destroy_all_preserves_real_players_and_default_name() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    assert_eq!(
        f.run(&Sender::Console, "dummies spawn", 1.0).unwrap(),
        "A dummy has been spawned."
    );
    let dummy = f.players.dummies()[0];
    assert_eq!(f.session.nickname(dummy), Some("Dummy"));
    let real_id = f.players.get(1).unwrap().player_id;
    assert_eq!(
        f.run(&Sender::Console, &format!("dummy destroy {real_id}"), 1.1)
            .unwrap(),
        "Done! The request affected 0 dummies!"
    );
    assert!(f.players.get(1).is_some());
    assert_eq!(f.players.dummies(), [dummy]);
    assert_eq!(
        f.run(&Sender::Console, "dummy s Another", 1.2).unwrap(),
        "A dummy has been spawned."
    );
    assert_eq!(
        f.run(&Sender::Console, "dummy remove all", 1.3).unwrap(),
        "All dummies have been destroyed."
    );
    assert!(f.players.dummies().is_empty());
    assert!(f.players.get(1).is_some());
    assert!(f.players.get(2).is_some());
}

#[test]
fn dummy_subcommands_validate_permissions_and_arguments() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    for command in [
        "dummy spawn Unauthorized",
        "dummy destroy all",
        "dummy follow 999",
        "dummy action 999 MouseLook CurrentHorizontal+1",
    ] {
        let reply = f.run(&Sender::Player(2), command, 1.0).unwrap();
        assert!(reply.contains("FacilityManagement"), "{command}: {reply}");
    }
    assert!(f.players.dummies().is_empty());
    assert_eq!(
        f.run(&Sender::Console, "dummy unknown", 1.0).unwrap(),
        "Please specify a valid subcommand (spawn/destroy/follow)."
    );
    assert_eq!(
        f.run(&Sender::Console, "dummy destroy", 1.0).unwrap(),
        "You must specify a dummy to destroy."
    );
    assert_eq!(
        f.run(&Sender::Console, "dummy action 999 MouseLook", 1.0)
            .unwrap(),
        "You must specify all arguments! (target, module, action)"
    );
    assert_eq!(
        f.run(&Sender::Console, "dummy destroy 999", 1.0).unwrap(),
        "Done! The request affected 0 dummies!"
    );
    assert_eq!(
        f.run(
            &Sender::Console,
            "dummy action 999 MouseLook CurrentHorizontal+1",
            1.0
        )
        .unwrap(),
        "Action requested on 0 dummies!"
    );
    f.roles.get_mut(1).unwrap().permissions |= perm::FACILITY_MANAGEMENT;
    assert_eq!(
        f.run(&Sender::Player(1), "dummy follow", 1.0).unwrap(),
        "You must specify a dummy to follow."
    );
}

#[test]
fn dummy_preserves_player_join_order() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.auth.settings.online_mode = false;
    f.run(&Sender::Console, "dummy spawn Between", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    f.server.on_connected(3, 1.0);
    f.server.set_ready(3);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, 1.0)
        .unwrap();
    f.session.on_player_added(3);
    f.session.set_nickname(3, "Third".to_owned());
    f.roles.on_player_added(3);
    f.join_order.push(3);
    assert_eq!(f.session.player_order(), &[1, 2, dummy, 3]);
    let panel = f
        .panel_request(admin::comms::id::PLAYER_LIST, "0 0 0")
        .unwrap();
    assert!(panel.find("Between").unwrap() < panel.find("Third").unwrap());
}

#[test]
fn dummy_follow_toggles_moves_and_cleans_up() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.waypoints = Waypoints::from_net_ids(vec![(1, [0.0; 3])]);
    f.run(&Sender::Console, "dummy spawn Follower", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::SCIENTIST);
    f.roles.get_mut(1).unwrap().permissions |= perm::FACILITY_MANAGEMENT;
    let command = format!("dummy follow {player_id}");
    assert_eq!(
        f.run(&Sender::Console, &command, 1.1).unwrap(),
        "This command can only be executed by a physical player."
    );
    assert!(
        f.run(&Sender::Player(2), &command, 1.1)
            .unwrap()
            .contains("FacilityManagement")
    );
    assert!(
        f.session
            .teleport(dummy, [0.0, 2.0, 0.0], &mut f.server, 1.1)
    );
    assert!(f.session.teleport(1, [5.0, 2.0, 0.0], &mut f.server, 1.1));
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.1);
    assert_eq!(
        f.run(&Sender::Player(1), &command, 1.1).unwrap(),
        "Done! The request affected 1 dummy!"
    );
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.11);
    assert!(
        f.session.role(dummy).unwrap().position[0] > 0.0,
        "dummy={:?}, target={:?}, follower={:?}, fpc={:?}",
        f.session.role(dummy),
        f.session.role(1),
        f.session.dummy_follow_target(dummy),
        f.session.fpc_state(dummy)
    );
    assert_eq!(f.session.dummy_follow_target(dummy), Some(1));

    assert!(f.session.teleport(1, [30.0, 2.0, 0.0], &mut f.server, 1.2));
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.2);
    assert_eq!(f.session.role(dummy).unwrap().position, [30.0, 2.0, 0.0]);
    f.run(&Sender::Player(1), &command, 1.3).unwrap();
    assert_eq!(f.session.dummy_follow_target(dummy), None);
    f.run(&Sender::Player(1), &command, 1.4).unwrap();
    f.session
        .on_disconnected(1, f.players.get(1).map(|p| p.net_id));
    assert_eq!(f.session.dummy_follow_target(dummy), None);
}

#[test]
fn dummy_follower_uses_scaled_simulation_time() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.waypoints = Waypoints::from_net_ids(vec![(1, [0.0; 3])]);
    f.run(&Sender::Console, "dummy spawn Follower", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    f.set_role(dummy, role::SCIENTIST);
    assert!(
        f.session
            .teleport(dummy, [0.0, 2.0, 0.0], &mut f.server, 1.0)
    );
    assert!(f.session.teleport(1, [5.0, 2.0, 0.0], &mut f.server, 1.0));
    f.session
        .update_with_simulation(&f.players, &mut f.world, &mut f.server, &[], 1.0, 1.0, 0.0);
    f.session.toggle_dummy_follow(dummy, 1);

    // One second of wall time at the IdleMode scale is 0.01 seconds in Unity.
    f.session.update_with_simulation(
        &f.players,
        &mut f.world,
        &mut f.server,
        &[],
        2.0,
        1.01,
        0.01,
    );
    let x = f.session.role(dummy).unwrap().position[0];
    assert!((x - 0.3).abs() < 0.01, "follower moved to x={x}");
}

#[test]
fn dummy_actions_change_movement_and_are_advertised_to_remote_admin() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.waypoints = Waypoints::from_net_ids(vec![(1, [0.0; 3])]);
    f.run(&Sender::Console, "dummy spawn Bot", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    let handle = f.players.get(dummy).unwrap();
    let no_role = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert_eq!(no_role, format!("$9 $9 ***{},", handle.net_id));
    f.set_role(dummy, role::SCIENTIST);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(
        panel.contains("___MouseLook,CurrentHorizontal-1,"),
        "{panel}"
    );
    assert!(panel.contains("___Motor,Walk left 0.05m,"), "{panel}");
    assert!(panel.contains("___FpcJumpController,Jump,"), "{panel}");
    let category = format!("dummy action {} MouseLook MouseLook", handle.player_id);
    assert_eq!(
        f.run(&Sender::Console, &category, 1.05).unwrap(),
        "Action requested on 0 dummies!"
    );
    let command = format!(
        "dummy action {} MouseLook CurrentHorizontal+45",
        handle.player_id
    );
    let old_yaw = f.session.role(dummy).unwrap().yaw;
    assert_eq!(
        f.run(&Sender::Console, &command, 1.1).unwrap(),
        "Action requested on 1 dummy!"
    );
    let new_yaw = f.session.role(dummy).unwrap().yaw;
    assert!(((new_yaw - old_yaw).rem_euclid(360.0) - 45.0).abs() < 0.001);
    assert!(
        f.session
            .teleport(dummy, [0.0, 2.0, 0.0], &mut f.server, 1.1)
    );
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.1);
    let walk = format!("dummy action {} Motor Walk_forward_0.5m", handle.player_id);
    assert_eq!(
        f.run(&Sender::Console, &walk, 1.11).unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.12);
    let position = f.session.role(dummy).unwrap().position;
    assert!(position[0].hypot(position[2]) > 0.1, "{position:?}");
    let bad = format!("dummy action {} MouseLook Unknown", handle.player_id);
    assert_eq!(
        f.run(&Sender::Console, &bad, 1.2).unwrap(),
        "Action requested on 0 dummies!"
    );
    let jump = format!("dummy action {} FpcJumpController Jump", handle.player_id);
    assert_eq!(
        f.run(&Sender::Console, &jump, 1.3).unwrap(),
        "Action requested on 1 dummy!"
    );
    assert!(!f.session.fpc_state(dummy).unwrap().grounded);
}

#[test]
fn dummy_item_actions_equip_holster_and_drop_every_matching_item() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn InventoryBot", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::CLASS_D);
    for _ in 0..2 {
        let reply = f
            .run(
                &Sender::Console,
                &format!("give {player_id} {}", item::MEDKIT),
                1.0,
            )
            .unwrap();
        assert!(!reply.contains("Failed"), "{reply}");
    }
    let medkits: Vec<_> = f
        .session
        .inventory_items(dummy)
        .into_iter()
        .filter_map(|(serial, kind)| (kind == item::MEDKIT).then_some(serial))
        .collect();
    assert_eq!(medkits.len(), 2);
    let name = f
        .schema
        .enum_name("ItemType", i64::from(item::MEDKIT))
        .unwrap()
        .to_owned();
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(
        panel.contains(&format!("___{name} (#{}),Equip,Drop,", medkits[0])),
        "{panel}"
    );
    assert!(
        panel.contains(&format!("___{name} (ANY),Equip,Drop,")),
        "{panel}"
    );
    let item_category = panel.find(&format!("___{name} (#{})", medkits[0])).unwrap();
    let movement_category = panel.find("___MouseLook,").unwrap();
    assert!(
        item_category < movement_category,
        "Inventory must be populated before PlayerRoleManager: {panel}"
    );
    let group = format!("{name}_(#{})", medkits[0]);
    // A category header selects the following actions; it is not itself callable.
    let category_only = format!("dummy action {player_id} {group} {group}");
    assert_eq!(
        f.run(&Sender::Console, &category_only, 1.09).unwrap(),
        "Action requested on 0 dummies!"
    );
    let equip = format!("dummy action {player_id} {group} Equip");
    assert_eq!(
        f.run(&Sender::Console, &equip, 1.1).unwrap(),
        "Action requested on 1 dummy!"
    );
    assert_eq!(f.session.inventory_current(dummy), medkits[0]);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(
        panel.contains(&format!("___{name} (#{}),Holster,Drop,", medkits[0])),
        "{panel}"
    );
    assert!(
        panel.contains("UsableItem->Start,UsableItem->Cancel,"),
        "{panel}"
    );
    let use_item = format!("dummy action {player_id} {group} UsableItem->Start");
    assert_eq!(
        f.run(&Sender::Console, &use_item, 1.11).unwrap(),
        "Action requested on 1 dummy!"
    );
    assert!(!f.session.inventories().unwrap().allow_holster(medkits[0]));
    let cancel_use = format!("dummy action {player_id} {group} UsableItem->Cancel");
    assert_eq!(
        f.run(&Sender::Console, &cancel_use, 1.12).unwrap(),
        "Action requested on 1 dummy!"
    );
    assert!(f.session.inventories().unwrap().allow_holster(medkits[0]));
    let holster = format!("dummy action {player_id} {group} Holster");
    assert_eq!(
        f.run(&Sender::Console, &holster, 1.2).unwrap(),
        "Action requested on 1 dummy!"
    );
    assert_eq!(f.session.inventory_current(dummy), 0);

    let equip_any = format!("dummy action {player_id} {name}_(ANY) Equip");
    assert_eq!(
        f.run(&Sender::Console, &equip_any, 1.3).unwrap(),
        "Action requested on 2 dummies!"
    );
    assert_eq!(f.session.inventory_current(dummy), medkits[1]);
    let before = f.session.pickup_views(&f.world).len();
    let drop_any = format!("dummy action {player_id} {name}_(ANY) Drop");
    assert_eq!(
        f.run(&Sender::Console, &drop_any, 1.4).unwrap(),
        "Action requested on 2 dummies!"
    );
    assert!(
        !f.session
            .inventory_items(dummy)
            .iter()
            .any(|(_, kind)| *kind == item::MEDKIT)
    );
    assert_eq!(f.session.pickup_views(&f.world).len(), before + 2);
}

/// A dummy's equipped item is part of its third-person model: observers must receive the
/// `Inventory.CurItem` SyncVar after `dummy action ... Equip`, even though the dummy sends no
/// owner-only input. The same delta is what makes its held weapon visible.
#[test]
fn dummy_equip_broadcasts_cur_item_to_observers() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    let identities = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/identities.json");
    let templates = sl_proto::Templates::load(&f.schema, &identities).unwrap();
    let factory =
        PlayerFactory::new(f.schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let inventory_component = factory
        .component_index("InventorySystem.Inventory")
        .unwrap() as usize;
    let player_template = templates
        .prefabs
        .values()
        .find(|t| t.behaviour_index("InventorySystem.Inventory").is_some())
        .expect("player prefab");
    let cur_item_index = player_template.behaviours[inventory_component]
        .sync_var_index("CurItem")
        .unwrap();

    f.run(&Sender::Console, "dummy spawn WireBot", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    let dummy_net_id = f.players.get(dummy).unwrap().net_id;
    f.set_role(dummy, role::CLASS_D);
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.run(
        &Sender::Console,
        &format!("give {player_id} {}", item::MEDKIT),
        1.0,
    )
    .unwrap();
    let serial = f
        .session
        .inventory_items(dummy)
        .into_iter()
        .find_map(|(serial, kind)| (kind == item::MEDKIT).then_some(serial))
        .expect("medkit in dummy inventory");

    // Clear the spawn/loadout state before the action so the assertion sees only the equip.
    // Mirror's `syncInterval` for Inventory is 0.1 s (identities.json), so the next flush must
    // be at least that far away to carry the new `CurItem` delta.
    f.update_gameplay(1.05);
    assert!(
        cur_item_deltas(
            &mut f,
            dummy_net_id,
            inventory_component,
            cur_item_index,
            1.05
        )
        .is_empty()
    );
    let equip = format!("dummy action {player_id} Medkit_(ANY) Equip");
    assert_eq!(
        f.run(&Sender::Console, &equip, 1.25).unwrap(),
        "Action requested on 1 dummy!"
    );
    assert_eq!(f.session.inventory_current(dummy), serial);
    let deltas = cur_item_deltas(
        &mut f,
        dummy_net_id,
        inventory_component,
        cur_item_index,
        1.25,
    );
    assert!(
        deltas
            .iter()
            .any(|(conn, ty, s)| { *conn == 2 && *ty == item::MEDKIT && *s == serial }),
        "observer must receive the dummy's CurItem: {deltas:?}"
    );
}

/// `CurItem` deltas from `EntityState` payloads sent to each connection.
fn cur_item_deltas(
    f: &mut Fixture,
    net_id: u32,
    component: usize,
    cur_index: usize,
    now: f64,
) -> Vec<(ConnectionId, i32, u16)> {
    f.server
        .flush_with_states(now, |conn| f.world.entity_states(conn, now));
    let mut out = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let Ok(Some(Message::EntityState {
                net_id: id,
                payload,
            })) = Message::decode(message)
            else {
                continue;
            };
            if id == net_id
                && let Some((ty, serial)) = decode_cur_item(&payload, component, cur_index)
            {
                out.push((tx.conn, ty, serial));
            }
        }
    }
    out
}

/// `Inventory.SerializeSyncVars`: component mask, list mask, per-class SyncVar mask and values.
/// `CurItem` is bit 1 of the first class level, written as `ItemType` (i32) + serial (u16).
fn decode_cur_item(payload: &[u8], component: usize, cur_index: usize) -> Option<(i32, u16)> {
    let mut r = NetworkReader::new(payload);
    let mask = r.read_var_u64().ok()?;
    if mask & (1u64 << (component & 31)) == 0 {
        return None;
    }
    for i in 0..=component {
        if mask & (1u64 << (i & 31)) == 0 {
            continue;
        }
        let len = r.read_u8().ok()? as usize;
        let body = r.read_bytes(len).ok()?;
        if i != component {
            continue;
        }
        let mut b = NetworkReader::new(body);
        let _lists = b.read_u64().ok()?;
        let dirty = b.read_u64().ok()?;
        if dirty & (1u64 << cur_index) == 0 {
            return None;
        }
        let ty = b.read_i32().ok()?;
        let serial = b.read_u16().ok()?;
        return Some((ty, serial));
    }
    None
}

#[test]
fn dummy_key_actions_follow_the_original_state_machine_and_drive_items() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn KeyBot", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::SCIENTIST);
    let reply = f
        .run(
            &Sender::Console,
            &format!("give {player_id} {}", item::COIN),
            1.0,
        )
        .unwrap();
    assert!(!reply.contains("Failed"), "{reply}");
    let serial = f
        .session
        .inventory_items(dummy)
        .into_iter()
        .find(|(_, kind)| *kind == item::COIN)
        .unwrap()
        .0;
    let name = f
        .schema
        .enum_name("ItemType", i64::from(item::COIN))
        .unwrap()
        .to_owned();
    let group = format!("{name}_(#{serial})");
    // A freshly given item is holstered: the original only registers emulated keys when a
    // live EquipUpdate polls them, so the panel must not offer them yet.
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("Equip,"), "{panel}");
    assert!(!panel.contains("InspectItem->Hold,"), "{panel}");
    assert!(!panel.contains("Shoot->Hold,"), "{panel}");
    assert!(!panel.contains("Zoom->Hold,"), "{panel}");
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} {group} Equip"),
            1.02,
        )
        .unwrap(),
        "Action requested on 1 dummy!"
    );
    // One item update frame is the first live poll that registers the listeners.
    f.session.update_dummy_keys(&f.players, 1.03);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("InspectItem->Hold,"), "{panel}");
    assert!(panel.contains("Shoot->Hold,"), "{panel}");
    assert!(panel.contains("Zoom->Hold,"), "{panel}");

    let click = format!("dummy action {player_id} {group} InspectItem->Click");
    assert_eq!(
        f.run(&Sender::Console, &click, 1.1).unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.11);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("InspectItem->Release,"), "{panel}");
    let outbox = f.session.inventories_mut().unwrap().take_outbox();
    assert!(
        outbox.iter().any(|message| matches!(
            &message.effect,
            sl_game::firearms::Effect::Rpc { payload, .. } if payload.len() == 1 && payload[0] <= 1
        )),
        "the coin's empty autosync must produce a flip RPC: {outbox:?}"
    );
    f.session.update_dummy_keys(&f.players, 1.12);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("InspectItem->Hold,"), "{panel}");
    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .take_outbox()
            .is_empty(),
        "a one-frame key must not fire twice"
    );

    let hold = format!("dummy action {player_id} {group} Zoom->Hold");
    assert_eq!(
        f.run(&Sender::Console, &hold, 1.2).unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.21);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("Zoom->Release,"), "{panel}");
    let release = format!("dummy action {player_id} {group} Zoom->Release");
    assert_eq!(
        f.run(&Sender::Console, &release, 1.3).unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.31);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("Zoom->Hold,"), "{panel}");

    assert_eq!(
        f.run(&Sender::Console, &format!("dummy destroy {player_id}"), 1.4)
            .unwrap(),
        "Done! The request affected 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.41);
    assert!(f.players.dummies().is_empty());
}

#[test]
fn dummy_panel_repeats_the_full_catalogue_on_every_request() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.run(&Sender::Console, "dummy spawn FeedBot", 1.0).unwrap();
    let first = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    let second = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    // `RaDummyActions.ReceiveData(CommandSender, string)` only reads `NonDirtyReceivers`:
    // no path ever adds a sender to that set in 14.2.9, so every request gathers the whole
    // catalogue again. Keeping the full feed is parity, not a missing optimization.
    assert_eq!(first, second);
    assert!(first.contains("***"), "{first}");
}

#[test]
fn dummy_item_keys_disappear_after_holster_and_cannot_fire() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn HolsterBot", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::SCIENTIST);
    assert!(
        !f.run(
            &Sender::Console,
            &format!("give {player_id} {}", item::COIN),
            1.0,
        )
        .unwrap()
        .contains("Failed")
    );
    let serial = f
        .session
        .inventory_items(dummy)
        .into_iter()
        .find(|(_, kind)| *kind == item::COIN)
        .unwrap()
        .0;
    let name = f
        .schema
        .enum_name("ItemType", i64::from(item::COIN))
        .unwrap()
        .to_owned();
    let group = format!("{name}_(#{serial})");
    f.run(
        &Sender::Console,
        &format!("dummy action {player_id} {group} Equip"),
        1.02,
    )
    .unwrap();
    f.session.update_dummy_keys(&f.players, 1.03);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("Shoot->Hold,"), "{panel}");

    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} {group} InspectItem->Click"),
            1.1,
        )
        .unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.11);
    assert!(
        !f.session
            .inventories_mut()
            .unwrap()
            .take_outbox()
            .is_empty()
    );

    // Holstering drops the listeners and their state, as the original emulator does.
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} {group} Holster"),
            1.2,
        )
        .unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.21);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(!panel.contains("Shoot->Hold,"), "{panel}");
    assert!(!panel.contains("Shoot->Release,"), "{panel}");
    assert!(!panel.contains("InspectItem->"), "{panel}");
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} {group} Shoot->Click"),
            1.3,
        )
        .unwrap(),
        "Action requested on 0 dummies!"
    );
    f.session.update_dummy_keys(&f.players, 1.31);
    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .take_outbox()
            .is_empty()
    );

    // Destroying the dummy removes both the state and the lazy registration.
    assert_eq!(
        f.run(&Sender::Console, &format!("dummy destroy {player_id}"), 1.4)
            .unwrap(),
        "Done! The request affected 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.41);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(!panel.contains("***"), "{panel}");
}

#[test]
fn dummy_firearm_key_click_fires_through_the_normal_command_handler() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn GunBot", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::CLASS_D);
    let reply = f
        .run(
            &Sender::Console,
            &format!("give {player_id} {}", item::GUN_COM15),
            1.0,
        )
        .unwrap();
    assert!(!reply.contains("Failed"), "{reply}");
    let serial = f
        .session
        .inventory_items(dummy)
        .into_iter()
        .find(|(_, kind)| *kind == item::GUN_COM15)
        .unwrap()
        .0;
    let name = f
        .schema
        .enum_name("ItemType", i64::from(item::GUN_COM15))
        .unwrap()
        .to_owned();
    let group = format!("{name}_(#{serial})");
    // Before Equip the weapon is holstered and no emulated key listener exists.
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(!panel.contains("Shoot->Hold,"), "{panel}");
    assert!(!panel.contains("Reload->Click,"), "{panel}");
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} {group} Equip"),
            1.02,
        )
        .unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.03);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("Shoot->Hold,"), "{panel}");
    assert!(panel.contains("Reload->Click,"), "{panel}");
    // Let the draw animation finish; the original chambers at the end of the draw.
    f.session.inventories_mut().unwrap().update(1.8);
    f.session.inventories_mut().unwrap().take_outbox();
    let click = format!("dummy action {player_id} {group} Shoot->Click");
    assert_eq!(
        f.run(&Sender::Console, &click, 1.9).unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.91);
    f.session.inventories_mut().unwrap().update(1.91);
    let outbox = f.session.inventories_mut().unwrap().take_outbox();
    assert!(
        outbox.iter().any(|message| matches!(
            message.effect,
            sl_game::firearms::Effect::Shot(_)
                | sl_game::firearms::Effect::Audio(_)
                | sl_game::firearms::Effect::AmmoChanged
        )),
        "the first trigger pull must chamber and fire: {outbox:?}"
    );
    // The rate limiter needs the original's inter-shot delay before another pull.
    f.session.inventories_mut().unwrap().update(2.5);
    assert_eq!(
        f.run(&Sender::Console, &click, 2.6).unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 2.61);
    f.session.inventories_mut().unwrap().update(2.61);
    let outbox = f.session.inventories_mut().unwrap().take_outbox();
    assert!(
        outbox.iter().any(|message| matches!(
            message.effect,
            sl_game::firearms::Effect::Shot(_)
                | sl_game::firearms::Effect::Audio(_)
                | sl_game::firearms::Effect::AmmoChanged
        )),
        "a dummy's Shoot key must reach the firearm handler: {outbox:?}"
    );
}

fn observer_autosync(f: &mut Fixture, serial: u16, now: f64) -> Vec<Vec<u8>> {
    use sl_game::firearms::{AUTOSYNC_MESSAGE, read_autosync};

    let id = mirror_proto::message_id(AUTOSYNC_MESSAGE);
    f.server.flush(now);
    let mut payloads = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        if tx.conn == 2 {
            for message in unbatch(&tx.data).unwrap().1 {
                if let Ok((header, payload)) = unpack(message)
                    && header == id
                    && let Ok((owner_serial, _, data)) = read_autosync(payload)
                    && owner_serial == serial
                {
                    payloads.push(data);
                }
            }
        }
    }
    payloads
}

fn observer_received(
    f: &mut Fixture,
    observer: ConnectionId,
    now: f64,
    matches: impl Fn(&[u8]) -> bool,
) -> bool {
    f.server.flush(now);
    let mut seen = false;
    while let Some(tx) = f.server.poll_transmit() {
        if tx.conn == observer {
            seen |= unbatch(&tx.data).unwrap().1.into_iter().any(&matches);
        }
    }
    seen
}

#[test]
fn dummy_join_preserves_authoritative_shoot_and_reload_and_their_observer_packets() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn Armed", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    f.set_role(dummy, role::CLASS_D);
    f.set_role(2, role::SCIENTIST);
    assert!(f.session.teleport(dummy, [0.0; 3], &mut f.server, 1.0));
    assert!(f.session.teleport(2, [2.0, 0.0, 0.0], &mut f.server, 1.0));
    let inv = f.session.inventories_mut().unwrap();
    inv.give(
        dummy,
        item::GUN_COM15,
        1,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
    );
    let serial = inv
        .items(dummy)
        .into_iter()
        .find(|&(_, kind)| kind == item::GUN_COM15)
        .unwrap()
        .0;
    let ammo_type = inv.firearms.reserve_ammo_type(serial).unwrap();
    let template = inv.firearms.templates.get(item::GUN_COM15).unwrap();
    let shooting = template.action_sync_id();
    let reloader = template.reloader_sync_id();
    assert!(
        inv.collect_ammo(
            dummy,
            ammo_type,
            10,
            &f.players,
            &f.world,
            &mut f.server,
            1.0
        ) > 0
    );
    let group = format!("GunCOM15_(#{serial})");
    f.update_gameplay(1.01);
    assert!(!f.server.has_connection(dummy));
    f.dummy_action(dummy, &group, "Equip", 1.02);
    assert_eq!(f.session.inventory_current(dummy), serial);
    for frame in 11..=30 {
        f.update_gameplay(f64::from(frame) * 0.1);
    }
    let _ = observer_autosync(&mut f, serial, 3.0);

    let ammo = |fixture: &Fixture| {
        let gun = fixture
            .session
            .inventories()
            .unwrap()
            .firearms
            .get(serial)
            .unwrap();
        gun.magazine_ammo() + gun.chambered()
    };
    let loaded = ammo(&f);
    let reserve = f
        .session
        .inventories()
        .unwrap()
        .reserve_ammo(dummy, ammo_type);
    f.dummy_action(dummy, &group, "Shoot->Click", 3.10);
    f.update_gameplay(3.11);
    f.update_gameplay(3.20);
    let after_shot = ammo(&f);
    assert_eq!(after_shot, loaded - 1);
    assert!(
        observer_autosync(&mut f, serial, 3.20)
            .iter()
            .any(|payload| payload.first() == Some(&shooting))
    );

    f.update_gameplay(3.8);
    f.dummy_action(dummy, &group, "Reload->Click", 3.9);
    for frame in 40..=90 {
        f.update_gameplay(f64::from(frame) * 0.1);
    }
    let reloaded = ammo(&f);
    assert!(reloaded > after_shot);
    let remaining = f
        .session
        .inventories()
        .unwrap()
        .reserve_ammo(dummy, ammo_type);
    assert_eq!(
        reloaded + i32::from(remaining),
        after_shot + i32::from(reserve)
    );
    assert!(
        observer_autosync(&mut f, serial, 9.0)
            .iter()
            .any(|payload| payload.first() == Some(&reloader))
    );
}

#[test]
fn dummy_join_preserves_micro_hid_hold_release_and_observer_cycle() {
    use sl_game::inventory::item;
    use sl_game::microhid::{input, phase};

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn Hid", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    f.set_role(dummy, role::CLASS_D);
    let inv = f.session.inventories_mut().unwrap();
    inv.give(
        dummy,
        item::MICRO_HID,
        1,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
    );
    let serial = inv
        .items(dummy)
        .into_iter()
        .find(|&(_, kind)| kind == item::MICRO_HID)
        .unwrap()
        .0;
    let cycle = inv.microhids.template.as_ref().unwrap().cycle_sync;
    let group = format!("MicroHID_(#{serial})");
    f.update_gameplay(1.01);
    assert!(!f.server.has_connection(dummy));
    f.dummy_action(dummy, &group, "Equip", 1.02);
    f.update_gameplay(1.03);
    f.update_gameplay(3.0);
    let _ = observer_autosync(&mut f, serial, 3.0);

    let read = |fixture: &Fixture| {
        let hid = fixture
            .session
            .inventories()
            .unwrap()
            .microhids
            .get(serial)
            .unwrap();
        (hid.input, hid.phase, hid.energy)
    };
    f.dummy_action(dummy, &group, "Shoot->Hold", 3.1);
    for frame in 32..=69 {
        f.update_gameplay(f64::from(frame) * 0.1);
    }
    let (keys, current_phase, energy) = read(&f);
    assert_eq!(keys, input::PRIMARY);
    assert_eq!(current_phase, phase::FIRING);
    assert!(energy < 1.0);
    assert!(
        observer_autosync(&mut f, serial, 6.9)
            .iter()
            .any(|payload| payload.first() == Some(&cycle))
    );
    f.dummy_action(dummy, &group, "Shoot->Release", 7.0);
    f.update_gameplay(7.1);
    assert_eq!(read(&f).0, 0);
    assert_eq!(read(&f).1, phase::WINDING_DOWN);
}

#[test]
fn dummy_join_preserves_grenade_drop_search_and_consumable_effects() {
    use mirror_proto::NetworkWriter;
    use sl_game::damage::{DamageHandler, translation};
    use sl_game::inventory::item;
    use sl_game::pickups::SEARCH_REQUEST;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn Supply", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    f.set_role(dummy, role::CLASS_D);
    f.set_role(2, role::SCIENTIST);
    f.session.config.spawn_protect.enabled = false;
    let identities = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/identities.json");
    let templates = sl_proto::Templates::load(&f.schema, &identities).unwrap();
    assert!(f.session.set_grenade_templates(&templates) > 0);
    let inv = f.session.inventories_mut().unwrap();
    for kind in [item::GRENADE_HE, item::MEDKIT] {
        inv.give(dummy, kind, 1, &f.players, &mut f.world, &mut f.server, 1.0);
    }
    let find_serial = |kind| {
        inv.items(dummy)
            .into_iter()
            .find(|&(_, item)| item == kind)
            .unwrap()
            .0
    };
    let grenade = find_serial(item::GRENADE_HE);
    let medkit = find_serial(item::MEDKIT);
    let grenade_type = f
        .schema
        .enum_name("ItemType", i64::from(item::GRENADE_HE))
        .unwrap();
    let label = format!("{grenade_type} (#{grenade})");
    let group = label.replace(' ', "_");
    f.update_gameplay(1.01);
    assert!(!f.server.has_connection(dummy));
    f.dummy_action(dummy, &group, "Equip", 1.02);
    f.update_gameplay(1.03);
    assert_eq!(f.session.inventory_current(dummy), grenade);
    let actions = f.session.dummy_actions(dummy);
    assert!(!actions.iter().any(|(item_group, action, _)| {
        item_group == &label && (action.starts_with("Shoot->") || action.starts_with("Zoom->"))
    }));
    f.dummy_action(dummy, &group, "Drop", 1.1);
    assert_eq!(f.session.inventory_current(dummy), 0);
    let pickup = f
        .session
        .pickup_views(&f.world)
        .into_iter()
        .find(|item| item.serial == grenade)
        .unwrap();
    assert_eq!(pickup.item_type, item::GRENADE_HE);
    assert!(!pickup.locked);
    assert!(
        f.session
            .teleport(dummy, pickup.position, &mut f.server, 1.11)
    );
    assert!(observer_received(&mut f, 2, 1.11, |message| {
        matches!(Message::decode(message), Ok(Some(Message::Spawn(spawn))) if spawn.net_id == pickup.net_id)
    }));

    // SearchRequest belongs to the interaction pipeline. It remains usable by a
    // server-driven hub even though there is no pickup action in DummyKeyEmulator.
    let mut request = NetworkWriter::new();
    request
        .write_u8(1)
        .write_u32(pickup.net_id)
        .write_f64(1.2)
        .write_f64(2.0);
    assert!(f.session.on_search(
        dummy,
        mirror_proto::message_id(SEARCH_REQUEST),
        request.as_bytes(),
        &mut f.world,
        &mut f.server,
        1.2
    ));
    f.update_gameplay(2.0);
    assert!(
        f.session
            .inventory_items(dummy)
            .contains(&(grenade, item::GRENADE_HE))
    );
    assert!(f.world.get(pickup.net_id).is_none());
    assert!(observer_received(&mut f, 2, 2.0, |message| {
        matches!(Message::decode(message), Ok(Some(Message::ObjectDestroy { net_id })) if net_id == pickup.net_id)
    }));

    let (_, dealt) = f.session.deal_damage(
        dummy,
        DamageHandler::universal(20.0, translation::UNKNOWN),
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.1,
    );
    assert_eq!(dealt, 20.0);
    let injured = f.session.health(dummy).unwrap().health;
    let group = format!("Medkit_(#{medkit})");
    f.dummy_action(dummy, &group, "Equip", 2.2);
    f.dummy_action(dummy, &group, "UsableItem->Start", 2.3);
    let start_packet = sl_game::medicines::status_message(medkit, true);
    assert!(observer_received(&mut f, 2, 2.3, |message| message == start_packet));
    for frame in 24..=100 {
        f.update_gameplay(f64::from(frame) * 0.1);
    }
    assert!(f.session.health(dummy).unwrap().health > injured);
    assert!(
        !f.session
            .inventory_items(dummy)
            .contains(&(medkit, item::MEDKIT))
    );

    // The same HE can still be armed and thrown through the normal player protocol after
    // transfer out of a Dummy's inventory.
    f.dummy_action(dummy, &label.replace(' ', "_"), "Drop", 10.1);
    let pickup = f
        .session
        .pickup_views(&f.world)
        .into_iter()
        .find(|item| item.serial == grenade)
        .unwrap();
    assert!(f.session.teleport(2, pickup.position, &mut f.server, 10.1));
    request.clear();
    request
        .write_u8(2)
        .write_u32(pickup.net_id)
        .write_f64(10.2)
        .write_f64(11.0);
    assert!(f.session.on_search(
        2,
        mirror_proto::message_id(SEARCH_REQUEST),
        request.as_bytes(),
        &mut f.world,
        &mut f.server,
        10.2
    ));
    f.update_gameplay(11.0);
    assert!(
        f.session
            .inventory_items(2)
            .contains(&(grenade, item::GRENADE_HE))
    );
    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .select(2, &grenade.to_le_bytes(), &f.players, &mut f.world)
            .is_some()
    );

    const BEGIN: u8 = 0;
    const FULL_THROW: u8 = 2;
    request.clear();
    request.write_u16(grenade).write_u8(BEGIN);
    assert!(f.session.on_throwable(
        2,
        request.as_bytes(),
        &f.players,
        &mut f.world,
        &mut f.server,
        11.1
    ));
    f.server.flush(11.1);
    while f.server.poll_transmit().is_some() {}
    request.clear();
    request
        .write_u16(grenade)
        .write_u8(FULL_THROW)
        .write_i8(0)
        .write_i8(0)
        .write_i8(0)
        .write_i8(i8::MAX);
    f.session
        .waypoints
        .relative(pickup.position)
        .write(&mut request);
    request.write_vector3([0.0; 3]);
    let before: std::collections::BTreeSet<_> = f.world.objects().map(|(id, _)| id).collect();
    assert!(f.session.on_throwable(
        2,
        request.as_bytes(),
        &f.players,
        &mut f.world,
        &mut f.server,
        13.0
    ));
    assert_eq!(f.world.objects().count(), before.len() + 1);
    let projectile = f
        .world
        .objects()
        .find(|(id, _)| !before.contains(id))
        .unwrap()
        .0;
    assert!(observer_received(&mut f, 1, 13.0, |message| {
        matches!(Message::decode(message), Ok(Some(Message::Spawn(spawn))) if spawn.net_id == projectile)
    }));
}

#[test]
fn dummy_flashlight_button_requires_the_mounted_attachment() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn FlashBot", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::CLASS_D);
    let reply = f
        .run(
            &Sender::Console,
            &format!("give {player_id} {}", item::GUN_COM15),
            1.0,
        )
        .unwrap();
    assert!(!reply.contains("Failed"), "{reply}");
    let serial = f
        .session
        .inventory_items(dummy)
        .into_iter()
        .find(|(_, kind)| *kind == item::GUN_COM15)
        .unwrap()
        .0;
    let name = f
        .schema
        .enum_name("ItemType", i64::from(item::GUN_COM15))
        .unwrap()
        .to_owned();
    let group = format!("{name}_(#{serial})");
    let (sync_id, bit) = {
        let inventories = f.session.inventories().unwrap();
        let template = inventories
            .firearms
            .templates
            .get(item::GUN_COM15)
            .expect("GunCom15 is extracted");
        let table = &template.attachment_table;
        let sync_id = table
            .flashlight_sync_id
            .expect("Com15 has a flashlight attachment");
        let index = table
            .attachment_sync_ids
            .iter()
            .position(|id| *id == sync_id)
            .expect("the flashlight is a code bit");
        (sync_id, 1u32 << index)
    };

    // Equip the weapon so its `DummyKeyEmulator` listeners register.
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} {group} Equip"),
            1.01,
        )
        .unwrap(),
        "Action requested on 1 dummy!"
    );
    f.session.update_dummy_keys(&f.players, 1.02);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains("Shoot->Hold,"), "{panel}");
    assert!(
        !panel.contains("ToggleFlashlight->Click,"),
        "an unmounted flashlight has no emulated key: {panel}"
    );
    // Mounting the attachment registers the key on the next frame; removing it unregisters.
    f.session
        .inventories_mut()
        .unwrap()
        .firearms
        .get_mut(serial)
        .unwrap()
        .code |= bit;
    f.session.update_dummy_keys(&f.players, 1.03);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(
        panel.contains("ToggleFlashlight->Click,"),
        "sync id {sync_id} must be advertised once mounted: {panel}"
    );
    f.session
        .inventories_mut()
        .unwrap()
        .firearms
        .get_mut(serial)
        .unwrap()
        .code &= !bit;
    f.session.update_dummy_keys(&f.players, 1.04);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(
        !panel.contains("ToggleFlashlight->Click,"),
        "stale registrations must be pruned: {panel}"
    );
}

/// Loads every role's extracted subroutine indices and returns the ones asserted below:
/// `(SCP-049 call, SCP-939 amnestic cloud)`.
fn install_role_key_params(f: &mut Fixture) -> Option<(u8, u8)> {
    let roles = &f.roles_data;
    let p049 = sl_game::scp049::Scp049Params::from_roles(roles)?;
    let p096 = sl_game::scp096::Scp096Params::from_roles(roles)?;
    let p106 = sl_game::scp106::Scp106Params::from_roles(roles)?;
    let p173 = sl_game::scp173::Scp173Params::from_roles(roles)?;
    let p939 = sl_game::scp939::Scp939Params::from_roles(roles)?;
    let p1507 = sl_game::scp1507::Scp1507Params::from_roles(roles)?;
    let p079 = sl_game::scp079::Params::from_roles(roles)?;
    let indices = (p049.call, p939.cloud);
    f.session.set_scp049(p049);
    f.session.set_scp096(p096);
    f.session.set_scp106(p106);
    f.session.set_scp173(p173);
    f.session.set_scp939(p939);
    f.session.set_scp1507(p1507);
    f.session
        .set_scp079(p079, sl_game::scp079::Cameras::default());
    Some(indices)
}

/// The `SubroutineMessage` RPCs produced by the real server handler after an emulated key.
fn role_key_rpcs(f: &mut Fixture, now: f64) -> Vec<SubroutineMessage> {
    f.server.flush(now);
    let id = mirror_proto::message_id(SUBROUTINE_MESSAGE);
    let mut out = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        if tx.conn != 2 {
            continue;
        }
        for message in unbatch(&tx.data).unwrap().1 {
            let Ok((header, payload)) = unpack(message) else {
                continue;
            };
            if header != id {
                continue;
            }
            if let Ok(msg) = SubroutineMessage::read(&mut NetworkReader::new(payload)) {
                out.push(msg);
            }
        }
    }
    out
}

#[test]
fn dummy_role_keys_are_catalogued_only_for_the_current_role() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if install_role_key_params(&mut f).is_none() {
        eprintln!("skipped: roles.json predates the subroutine data");
        return;
    }
    f.run(&Sender::Console, "dummy spawn AbilityBot", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    // SCP-079 is deliberately omitted: its role state only spawns when the map's camera
    // registry has a default camera, which this minimal fixture does not install.
    let expected: [(i8, &[&str]); 6] = [
        (
            role::SCP_049,
            &[
                "___Scp049CallAbility,",
                "Reload->Hold,",
                "___Scp049SenseAbility,",
                "ToggleFlashlight->Hold,",
            ],
        ),
        (
            role::SCP_096,
            &[
                "___Scp096ChargeAbility,",
                "Zoom->Hold,",
                "___Scp096RageCycleAbility,",
                "Reload->Hold,",
            ],
        ),
        (role::SCP_106, &["___Scp106StalkAbility,", "Run->Hold,"]),
        (
            role::SCP_173,
            &[
                "___Scp173TantrumAbility,",
                "ToggleFlashlight->Hold,",
                "___Scp173BreakneckSpeedsAbility,",
                "Run->Hold,",
            ],
        ),
        (
            role::SCP_939,
            &[
                "___Scp939FocusKeySync,",
                "Sneak->Hold,",
                "___Scp939AmnesticCloudAbility,",
                "ToggleFlashlight->Hold,",
            ],
        ),
        (
            role::FLAMINGO,
            &["___Scp1507VocalizeAbility,", "ToggleFlashlight->Hold,"],
        ),
    ];
    for (r, entries) in expected {
        f.set_role(dummy, r);
        f.session
            .update_dummy_role_keys(&f.players, &mut f.world, &mut f.server, 1.01);
        let panel = f
            .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
            .unwrap();
        for entry in entries {
            assert!(
                panel.contains(entry),
                "role {r}: {entry} missing in {panel}"
            );
        }
        // Abilities of a different role must not bleed into the catalogue.
        assert!(
            !panel.contains("___Scp106StalkAbility,") || r == role::SCP_106,
            "role {r}: {panel}"
        );
        let player_id = f.players.get(dummy).unwrap().player_id;
        assert_eq!(
            f.run(
                &Sender::Console,
                &format!(
                    "dummy action {player_id} {module} {action}",
                    module = entries[0].trim_start_matches("___").trim_end_matches(','),
                    action = entries[1].trim_end_matches(',')
                ),
                1.02,
            )
            .unwrap(),
            "Action requested on 1 dummy!"
        );
    }
    // A role change destroys the old subroutine listeners and their state.
    f.set_role(dummy, role::CLASS_D);
    f.session
        .update_dummy_role_keys(&f.players, &mut f.world, &mut f.server, 1.03);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(!panel.contains("___Scp1507VocalizeAbility,"), "{panel}");
    let player_id = f.players.get(dummy).unwrap().player_id;
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} Scp1507VocalizeAbility ToggleFlashlight->Click"),
            1.04,
        )
        .unwrap(),
        "Action requested on 0 dummies!"
    );
}

#[test]
fn dummy_role_key_synthesizes_a_real_subroutine_command() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let Some((call, _)) = install_role_key_params(&mut f) else {
        eprintln!("skipped: roles.json predates the subroutine data");
        return;
    };
    f.run(&Sender::Console, "dummy spawn CallBot", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::SCP_049);
    f.update_gameplay(1.01);
    assert!(!f.server.has_connection(dummy));
    let _ = role_key_rpcs(&mut f, 1.02);

    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} Scp049CallAbility Reload->Click"),
            1.03,
        )
        .unwrap(),
        "Action requested on 1 dummy!"
    );
    f.update_gameplay(1.04);
    let rpcs = role_key_rpcs(&mut f, 1.05);
    assert!(
        rpcs.iter().any(|msg| {
            msg.index == call && msg.target == player_id && msg.role == role::SCP_049
        }),
        "the call key must reach Scp049CallAbility.ServerProcessCmd: {rpcs:?}"
    );
}

#[test]
fn dummy_held_role_key_writes_bool_payloads_on_press_and_release() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let Some((_, cloud)) = install_role_key_params(&mut f) else {
        eprintln!("skipped: roles.json predates the subroutine data");
        return;
    };
    f.run(&Sender::Console, "dummy spawn CloudBot", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::SCP_939);
    f.update_gameplay(1.45);
    assert!(!f.server.has_connection(dummy));
    let _ = role_key_rpcs(&mut f, 1.5);
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("dummy action {player_id} Scp939AmnesticCloudAbility ToggleFlashlight->Hold"),
            1.5,
        )
        .unwrap(),
        "Action requested on 1 dummy!"
    );
    f.update_gameplay(1.51);
    let rpcs = role_key_rpcs(&mut f, 1.51);
    assert!(
        rpcs.iter().any(|msg| {
            msg.index == cloud
                && msg.target == player_id
                && msg.role == role::SCP_939
                && msg.payload.first() == Some(&1)
        }),
        "the hold must start the cloud with a true byte: {rpcs:?}"
    );

    assert_eq!(
        f.run(
            &Sender::Console,
            &format!(
                "dummy action {player_id} Scp939AmnesticCloudAbility ToggleFlashlight->Release"
            ),
            1.6,
        )
        .unwrap(),
        "Action requested on 1 dummy!"
    );
    f.update_gameplay(1.61);
    let rpcs = role_key_rpcs(&mut f, 1.61);
    assert!(
        rpcs.iter().any(|msg| {
            msg.index == cloud
                && msg.target == player_id
                && msg.role == role::SCP_939
                && msg.payload.first() == Some(&0)
        }),
        "the release must cancel the cloud with a false byte: {rpcs:?}"
    );
}

#[test]
fn dummy_late_join_uses_shared_user_id_after_round_start() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.config.late_join_time = 100.0;
    f.session.config.team_queue = "1".to_owned();
    assert!(f.session.force_start(&mut f.world, 0.0));
    let ready: Vec<_> = f
        .join_order
        .iter()
        .map(|&conn| (conn, format!("ID_{conn}")))
        .collect();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 1.0);
    assert!(f.session.round_started());
    f.run(&Sender::Console, "dummy spawn First", 2.0).unwrap();
    let first = f.players.dummies()[0];
    assert_eq!(f.session.role(first).unwrap().role, role::FACILITY_GUARD);
    f.run(&Sender::Console, "dummy spawn Second", 3.0).unwrap();
    let second = f.players.dummies()[1];
    assert_eq!(f.session.role(second).unwrap().role, role::SPECTATOR);
    f.run(&Sender::Console, "dummy destroy all", 4.0).unwrap();
    f.run(&Sender::Console, "dummy spawn Third", 5.0).unwrap();
    assert_eq!(
        f.session.role(f.players.dummies()[0]).unwrap().role,
        role::SPECTATOR
    );
}

#[test]
fn dummy_present_at_round_start_counts_as_previously_spawned() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.config.late_join_time = 100.0;
    f.session.config.team_queue = "1".to_owned();
    f.run(&Sender::Console, "dummy spawn Original", 0.5)
        .unwrap();
    let original = f.players.dummies()[0];
    assert!(f.session.force_start(&mut f.world, 0.0));
    let ready = vec![(original, sl_game::auth::DUMMY_USER_ID.to_owned())];
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 1.0);
    assert!(sl_game::roles::is_human(
        f.session.role(original).unwrap().role
    ));
    f.run(&Sender::Console, "dummy spawn Late", 2.0).unwrap();
    assert_eq!(
        f.session.role(f.players.dummies()[1]).unwrap().role,
        role::SPECTATOR
    );
}

#[test]
fn setconfig_needs_the_server_configs_permission() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f
        .run(&Sender::Player(2), "setconfig FRIENDLY_FIRE true", 1.0)
        .unwrap();
    assert!(response.contains("You don't have permissions"));
    assert!(response.contains("ServerConfigs"));
    assert!(!f.session.config.friendly_fire);
}

#[test]
fn setconfig_validates_the_option_and_the_value() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f.run(&Sender::Console, "setconfig", 1.0).unwrap();
    assert!(response.starts_with("To execute this command provide at least 2 arguments!"));
    let response = f.run(&Sender::Console, "setconfig NOPE 1", 1.0).unwrap();
    assert_eq!(response, "Invalid config NOPE");
    let response = f
        .run(&Sender::Console, "setconfig FRIENDLY_FIRE maybe", 1.0)
        .unwrap();
    assert_eq!(
        response,
        "FRIENDLY_FIRE has invalid value, maybe is not a valid bool!"
    );
}

#[test]
fn setconfig_flips_friendly_fire_with_toggle() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f
        .run(&Sender::Console, "setconfig FRIENDLY_FIRE true", 1.0)
        .unwrap();
    assert_eq!(
        response,
        "Done! Config [FRIENDLY_FIRE] has been set to [True]!"
    );
    assert!(f.session.config.friendly_fire);
    let response = f
        .run(&Sender::Console, "setconfig FRIENDLY_FIRE toggle", 1.0)
        .unwrap();
    assert_eq!(
        response,
        "Done! Config [FRIENDLY_FIRE] has been set to [False]!"
    );
    assert!(!f.session.config.friendly_fire);
}

#[test]
fn setconfig_spawn_protect_and_player_list_title() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f
        .run(
            &Sender::Console,
            "setconfig SPAWN_PROTECT_ENABLED true",
            1.0,
        )
        .unwrap();
    assert_eq!(
        response,
        "Done! Config [SPAWN_PROTECT_ENABLED] has been set to [True]!"
    );
    assert!(f.session.config.spawn_protect.enabled);
    let response = f
        .run(&Sender::Console, "setconfig SPAWN_PROTECT_TIME 12", 1.0)
        .unwrap();
    assert_eq!(
        response,
        "Done! Config [SPAWN_PROTECT_TIME] has been set to [12]!"
    );
    assert_eq!(f.session.config.spawn_protect.duration, 12.0);
    let response = f
        .run(
            &Sender::Console,
            "setconfig PLAYER_LIST_TITLE My Server",
            1.0,
        )
        .unwrap();
    assert_eq!(
        response,
        "Done! Config [PLAYER_LIST_TITLE] has been set to [My Server]!"
    );
    assert_eq!(f.session.config.player_list_title, "My Server");
    let response = f
        .run(&Sender::Console, "setconfig PD_REFRESH_EXIT true", 1.0)
        .unwrap();
    assert_eq!(
        response,
        "Done! Config [PD_REFRESH_EXIT] has been set to [True]!"
    );
}

#[test]
fn remoteconsole_runs_a_console_command_and_rejects_central_ones() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f.run(&Sender::Console, "remoteconsole lenny", 1.0).unwrap();
    assert_eq!(response, "Command \"lenny \" executed in server console!");
    let response = f
        .run(&Sender::Player(2), "remoteconsole lenny", 1.0)
        .unwrap();
    assert!(response.contains("You don't have permissions"));
    let response = f
        .run(&Sender::Console, "remoteconsole !grant", 1.0)
        .unwrap();
    assert!(response.contains("central server commands"));
    let response = f.run(&Sender::Console, "remoteconsole", 1.0).unwrap();
    assert!(response.starts_with("To execute this command provide at least 1 argument!"));
}

#[test]
fn elevator_list_names_every_group() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    // No extracted elevator chambers: every group reports itself missing.
    let response = f.run(&Sender::Console, "elevator list", 1.0).unwrap();
    assert!(response.starts_with("Detected the following elevators:"));
    assert!(response.contains("Elevator \"GateA01\" does not exist."));
    assert!(response.contains("Elevator \"GateA02\" does not exist."));
    let response = f.run(&Sender::Player(2), "elevator list", 1.0).unwrap();
    assert!(response.contains("You don't have permissions"));
    assert!(response.contains("FacilityManagement"));
    let response = f.run(&Sender::Console, "elevator lock 999", 1.0).unwrap();
    assert_eq!(response, "Elevator \"999\" not found.");
    let response = f.run(&Sender::Console, "elevator send all 1", 1.0).unwrap();
    assert!(!response.is_empty());
}

#[test]
fn stare_rejects_the_console_and_simulates_an_scp173_stare() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f.run(&Sender::Console, "stare 5", 1.0).unwrap();
    assert_eq!(response, "Only players can run this command.");
    // A human: logged, nothing replied (the original's null response).
    let response = f.run(&Sender::Player(1), "stare 5", 1.0).unwrap();
    assert!(response.is_empty());
    // SCP-173 without its tracker extracted cannot stare.
    f.set_role(1, role::SCP_173);
    let response = f.run(&Sender::Player(1), "stare 5", 1.0).unwrap();
    assert!(response.ends_with("observers tracker not found!"));
    let Some(params) = sl_game::scp173::Scp173Params::from_roles(&f.roles_data) else {
        eprintln!("skipped: roles.json predates the subroutine data");
        return;
    };
    f.session.set_scp173(params);
    f.set_role(1, role::SCP_173);
    let response = f.run(&Sender::Player(1), "stare 5", 1.0).unwrap();
    assert_eq!(response, "SCP-173 stared at successfully!");
    let response = f.run(&Sender::Player(1), "stare abc", 1.0).unwrap();
    assert!(response.starts_with("To execute this command provide the duration!"));
}

#[test]
fn state096_requires_scp096() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f.run(&Sender::Player(1), "096state", 1.0).unwrap();
    assert_eq!(response, "You must be SCP-096 to use this command.");
    let Some(params) = sl_game::scp096::Scp096Params::from_roles(&f.roles_data) else {
        eprintln!("skipped: roles.json predates the subroutine data");
        return;
    };
    f.session.set_scp096(params);
    f.set_role(1, role::SCP_096);
    let response = f.run(&Sender::Player(1), "096state", 1.0).unwrap();
    assert_eq!(
        response,
        "Your current state server-side is: RageState: Docile | AbilityState: None"
    );
}

#[test]
fn scp3114history_starts_empty() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f.run(&Sender::Console, "scp3114history", 1.0).unwrap();
    assert_eq!(
        response,
        "There are no recorded SCP-3114 instances this round."
    );
    let response = f.run(&Sender::Player(2), "scp3114history", 1.0).unwrap();
    assert!(response.contains("You don't have permissions"));
    assert!(response.contains("PlayersManagement"));
}

#[test]
fn spawn_protection_cancels_damage_after_a_role_change() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.config.spawn_protect = sl_game::spawn_protect::SpawnProtection {
        enabled: true,
        can_shoot: false,
        prevent_all: false,
        duration: 8.0,
        teams: vec![i32::from(sl_game::roles::team::CLASS_D)],
    };
    // The role change grants the effect (SpawnProtected.TryGiveProtection).
    f.set_role(2, role::CLASS_D);
    let before = f.session.health(2).unwrap().health;
    let (outcome, dealt) = f.session.deal_damage(
        2,
        sl_game::damage::DamageHandler::universal(10.0, sl_game::damage::translation::UNKNOWN),
        Some(1),
        &f.players,
        &mut f.world,
        &mut f.server,
        0.6,
    );
    assert_eq!(outcome, sl_game::damage::Outcome::Nothing);
    assert_eq!(dealt, 0.0);
    assert_eq!(f.session.health(2).unwrap().health, before);
    // 15.0 `PlayerStats.DealDamage` refuses every handler while SpawnProtected
    // is enabled, including attacker-less world damage.
    let (_, dealt) = f.session.deal_damage(
        2,
        sl_game::damage::DamageHandler::universal(10.0, sl_game::damage::translation::UNKNOWN),
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.6,
    );
    assert_eq!(dealt, 0.0);
    f.session.config.spawn_protect.prevent_all = true;
    f.set_role(2, role::CLASS_D);
    let (_, dealt) = f.session.deal_damage(
        2,
        sl_game::damage::DamageHandler::universal(10.0, sl_game::damage::translation::UNKNOWN),
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.7,
    );
    assert_eq!(dealt, 0.0);
    // can_shoot: a protected attacker deals no damage either.
    f.session.config.spawn_protect.prevent_all = false;
    f.session.config.spawn_protect.can_shoot = true;
    f.set_role(1, role::CLASS_D);
    f.set_role(2, role::CLASS_D);
    let (_, dealt) = f.session.deal_damage(
        2,
        sl_game::damage::DamageHandler::universal(10.0, sl_game::damage::translation::UNKNOWN),
        Some(1),
        &f.players,
        &mut f.world,
        &mut f.server,
        0.8,
    );
    assert_eq!(dealt, 0.0);
}

#[test]
fn plugin_damage_hook_modifies_or_cancels_the_real_damage_pipeline() {
    use sl_plugin_api::{BeforeDamage, Cancellable};

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.set_role(2, role::CLASS_D);
    let initial = f.session.health(2).unwrap().health;
    let group = f.server.plugin_events().new_group().unwrap();
    f.server
        .plugin_events()
        .subscribe_with_priority::<BeforeDamage>(Some(group), 0, |event| {
            assert_eq!(event.victim(), 2);
            assert!(!event.set_damage(f32::NAN));
            assert!(!event.set_damage(-2.0));
            assert!(!event.set_damage(f32::MAX));
            assert!(event.set_damage(5.0));
        })
        .unwrap();
    let hit =
        || sl_game::damage::DamageHandler::universal(10.0, sl_game::damage::translation::UNKNOWN);
    let (outcome, dealt) =
        f.session
            .deal_damage(2, hit(), None, &f.players, &mut f.world, &mut f.server, 1.0);
    assert!(matches!(outcome, sl_game::damage::Outcome::Damaged { .. }));
    assert_eq!(dealt, 5.0);
    assert_eq!(f.session.health(2).unwrap().health, initial - 5.0);
    f.server.plugin_events().unsubscribe_group(group);
    f.server
        .plugin_events()
        .subscribe::<BeforeDamage>(|event| event.cancel())
        .unwrap();
    let (outcome, dealt) =
        f.session
            .deal_damage(2, hit(), None, &f.players, &mut f.world, &mut f.server, 2.0);
    assert_eq!(outcome, sl_game::damage::Outcome::Nothing);
    assert_eq!(dealt, 0.0);
    assert_eq!(f.session.health(2).unwrap().health, initial - 5.0);
}

// --- Friendly Fire Detector -------------------------------------------------------------

/// A config with only the Respawn detector live, for the wiring tests.
fn only_spawn_detector(
    action: sl_game::friendly_fire::Action,
    damage: f32,
) -> sl_game::friendly_fire::Config {
    let mut config = sl_game::friendly_fire::Config::default();
    for d in &mut config.detectors {
        d.enabled = false;
    }
    let spawn = &mut config.detectors[3];
    spawn.enabled = true;
    spawn.action = action;
    spawn.damage = damage;
    spawn.kills = 0;
    config
}

impl Fixture {
    fn attacker(&self, conn: ConnectionId, role: i8) -> sl_game::damage::Attacker {
        let handle = self.players.get(conn).unwrap();
        sl_game::damage::Attacker {
            net_id: handle.net_id,
            player_id: handle.player_id,
            nickname: format!("Player{conn}"),
            role,
            unit_name_id: 0,
        }
    }

    fn hurt(
        &mut self,
        victim: ConnectionId,
        attacker: sl_game::damage::Attacker,
        damage: f32,
        kind: sl_game::damage::Kind,
        now: f64,
    ) -> (sl_game::damage::Outcome, f32) {
        let handler = sl_game::damage::DamageHandler {
            attacker: Some(attacker),
            damage,
            kind,
        };
        // Friendly damage is zeroed while `friendly_fire` is off; the detector counts the
        // post-multiplier damage the victim actually takes.
        self.session.config.spawn_protect.enabled = false;
        self.session.config.friendly_fire = true;
        self.session.config.friendly_fire_multiplier = 1.0;
        self.session.deal_damage(
            victim,
            handler,
            Some(1),
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
        )
    }
}

#[test]
fn friendly_fire_detector_counts_friendly_damage_for_the_main_loop() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.set_role(1, role::FACILITY_GUARD);
    f.set_role(2, role::FACILITY_GUARD);
    f.session.set_friendly_fire_config(only_spawn_detector(
        sl_game::friendly_fire::Action::Kick,
        5.0,
    ));
    let attacker = f.attacker(1, role::FACILITY_GUARD);
    let (outcome, _) = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp { translation: 16 },
        1.0,
    );
    assert!(matches!(outcome, sl_game::damage::Outcome::Damaged { .. }));
    let triggers = f.session.take_friendly_fire_triggers();
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].detector, "Respawn");
    assert_eq!(triggers[0].action, sl_game::friendly_fire::Action::Kick);
    assert_eq!(triggers[0].nickname, "Player1");
    assert_eq!(triggers[0].role, role::FACILITY_GUARD);
    assert!(triggers[0].user_id.is_none());
}

#[test]
fn friendly_fire_detector_skips_other_factions_and_immunity() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.set_role(1, role::CHAOS_CONSCRIPT);
    f.set_role(2, role::FACILITY_GUARD);
    f.session.set_friendly_fire_config(only_spawn_detector(
        sl_game::friendly_fire::Action::Kill,
        1.0,
    ));
    let attacker = f.attacker(1, role::CHAOS_CONSCRIPT);
    let _ = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp { translation: 16 },
        1.0,
    );
    assert!(f.session.take_friendly_fire_triggers().is_empty());

    // Same faction, but the attacker carries FriendlyFireDetectorImmunity.
    f.set_role(1, role::FACILITY_GUARD);
    let attacker = f.attacker(1, role::FACILITY_GUARD);
    f.session.set_sss_permissions(
        [(
            1,
            sl_admin::permissions::perm::FRIENDLY_FIRE_DETECTOR_IMMUNITY,
        )]
        .into_iter()
        .collect(),
    );
    let _ = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp { translation: 16 },
        2.0,
    );
    assert!(f.session.take_friendly_fire_triggers().is_empty());

    // Without the bit the hit counts again.
    f.session.set_sss_permissions(HashMap::new());
    let attacker = f.attacker(1, role::FACILITY_GUARD);
    let _ = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp { translation: 16 },
        3.0,
    );
    assert_eq!(f.session.take_friendly_fire_triggers().len(), 1);
}

#[test]
fn friendly_fire_detector_ignores_class_d_teamkills_when_configured() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.set_role(1, role::CLASS_D);
    f.set_role(2, role::CLASS_D);
    let mut config = only_spawn_detector(sl_game::friendly_fire::Action::Kill, 1.0);
    config.ignore_class_d = true;
    f.session.set_friendly_fire_config(config.clone());
    let attacker = f.attacker(1, role::CLASS_D);
    let _ = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp { translation: 16 },
        1.0,
    );
    assert!(f.session.take_friendly_fire_triggers().is_empty());

    // A staff attacker on a Class-D victim is not friendly fire at all (factions differ).
    f.set_role(1, role::FACILITY_GUARD);
    let attacker = f.attacker(1, role::FACILITY_GUARD);
    let _ = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp { translation: 16 },
        2.0,
    );
    assert!(f.session.take_friendly_fire_triggers().is_empty());

    // With the setting off, Class-D on Class-D counts again.
    f.set_role(1, role::CLASS_D);
    config.ignore_class_d = false;
    f.session.set_friendly_fire_config(config);
    let attacker = f.attacker(1, role::CLASS_D);
    let _ = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp { translation: 16 },
        3.0,
    );
    assert_eq!(f.session.take_friendly_fire_triggers().len(), 1);
}

#[test]
fn friendly_fire_detector_ignores_marshmallow_and_scp018() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.set_role(1, role::FACILITY_GUARD);
    f.set_role(2, role::FACILITY_GUARD);
    f.session.set_friendly_fire_config(only_spawn_detector(
        sl_game::friendly_fire::Action::Kill,
        1.0,
    ));
    let attacker = f.attacker(1, role::FACILITY_GUARD);
    let _ = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp1509 {
            move_direction: [0.0; 3],
        },
        1.0,
    );
    assert!(f.session.take_friendly_fire_triggers().is_empty());
}

#[test]
fn explosion_after_disconnecting_reports_a_disconnected_attacker() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.config.spawn_protect.enabled = false;
    f.set_role(2, role::FACILITY_GUARD);
    let mut config = sl_game::friendly_fire::Config::default();
    config.explosion.action = sl_game::friendly_fire::Action::Ban;
    config.explosion.ban_time = 42;
    f.session.set_friendly_fire_config(config);
    // The grenade's owner is gone: net id 999 is not connected.
    let ghost = sl_game::damage::Attacker {
        net_id: 999,
        player_id: 7,
        nickname: "Gone".into(),
        role: role::CHAOS_CONSCRIPT,
        unit_name_id: 0,
    };
    let handler = sl_game::damage::DamageHandler {
        attacker: Some(ghost),
        damage: sl_game::damage::KILL,
        kind: sl_game::damage::Kind::Explosion {
            force: [0.0; 3],
            explosion_type: 0,
        },
    };
    let (outcome, _) = f.session.deal_damage(
        2,
        handler,
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
    );
    assert_eq!(outcome, sl_game::damage::Outcome::Death);
    let triggers = f.session.take_friendly_fire_triggers();
    // The hurt event sees a hub-less attacker and only the death event reports.
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].conn, None);
    assert_eq!(triggers[0].detector, "Explosion After Disconnection");
    assert_eq!(triggers[0].ban_time, 42);
    assert_eq!(triggers[0].nickname, "Gone");
}

#[test]
fn friendly_fire_detector_command_status_pause_and_stats() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f
        .run(&Sender::Player(2), "friendlyfiredetector status", 1.0)
        .unwrap();
    assert!(response.contains("You don't have permissions"));
    assert!(response.contains("PlayersManagement"));

    let response = f.run(&Sender::Console, "ffd status", 1.0).unwrap();
    assert_eq!(
        response,
        "FFD#Friendly fire detector is currently **NOT** paused."
    );
    let response = f.run(&Sender::Console, "ffd pause", 1.0).unwrap();
    assert_eq!(response, "Friendly fire detector has been paused.");
    let response = f.run(&Sender::Console, "ffd pause", 1.0).unwrap();
    assert_eq!(response, "Friendly fire detector is already paused.");
    let response = f.run(&Sender::Console, "ffd status", 1.0).unwrap();
    assert_eq!(response, "FFD#Friendly fire detector is currently paused.");

    // A paused detector counts nothing.
    f.set_role(1, role::FACILITY_GUARD);
    f.set_role(2, role::FACILITY_GUARD);
    f.session.set_friendly_fire_config(only_spawn_detector(
        sl_game::friendly_fire::Action::Kill,
        1.0,
    ));
    let attacker = f.attacker(1, role::FACILITY_GUARD);
    let _ = f.hurt(
        2,
        attacker,
        10.0,
        sl_game::damage::Kind::Scp { translation: 16 },
        1.0,
    );
    assert!(f.session.take_friendly_fire_triggers().is_empty());

    let response = f.run(&Sender::Console, "ffd unpause", 1.0).unwrap();
    assert_eq!(response, "Friendly fire detector has been unpaused.");
    let response = f.run(&Sender::Console, "ffd unpause", 1.0).unwrap();
    assert_eq!(response, "Friendly fire detector is not paused.");

    let id = f.players.get(1).unwrap().player_id;
    let response = f.run(&Sender::Console, &format!("ffd {id}"), 1.0).unwrap();
    assert!(response.starts_with(
        "--- Friendly Fire Detector Stats ---\nKills - Damage dealt\n\nRound: 0 - 0\nLife: 0 - 0\nWindow: 0 - 0 [Window: 180s]\nRespawn: 0 - 0 [Window: 120s]"
    ));
    let response = f.run(&Sender::Console, "ffd 999", 1.0).unwrap();
    assert_eq!(
        response,
        "FFD command requires exact one selected player, not an array of players!"
    );
    let ids = format!(
        "{}.{}",
        f.players.get(1).unwrap().player_id,
        f.players.get(2).unwrap().player_id
    );
    let response = f.run(&Sender::Console, &format!("ffd {ids}"), 1.0).unwrap();
    assert_eq!(
        response,
        "FFD command requires exact one selected player, not an array of players!"
    );
    let response = f.run(&Sender::Console, "ffd", 1.0).unwrap();
    assert!(response.starts_with("To execute this command provide at least 1 argument!"));
}

#[test]
fn multiple_dummies_share_the_dummy_id_with_distinct_identities() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.run(&Sender::Console, "dummy spawn Alpha", 1.0).unwrap();
    f.run(&Sender::Console, "dummy spawn Beta", 1.1).unwrap();
    let dummies = f.players.dummies().to_vec();
    assert_eq!(dummies.len(), 2);
    let first = f.players.get(dummies[0]).unwrap();
    let second = f.players.get(dummies[1]).unwrap();
    assert_ne!(dummies[0], dummies[1]);
    assert_ne!(first.net_id, second.net_id);
    assert_ne!(first.player_id, second.player_id);
    assert_eq!(
        f.auth.user_id(dummies[0]),
        Some(sl_game::auth::DUMMY_USER_ID)
    );
    assert_eq!(
        f.auth.user_id(dummies[1]),
        Some(sl_game::auth::DUMMY_USER_ID)
    );

    // Both dummies are addressed by the RA dummy action feed and the player list, while the
    // shared `ID_Dummy` targets both when a command names either nickname.
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(panel.contains(&format!("***{},", first.net_id)), "{panel}");
    assert!(panel.contains(&format!("***{},", second.net_id)), "{panel}");
    let list = f
        .panel_request(admin::comms::id::PLAYER_LIST, "0 0 0")
        .unwrap();
    assert!(list.contains("Alpha"), "{list}");
    assert!(list.contains("Beta"), "{list}");
    let players = f.run(&Sender::Console, "players", 1.2).unwrap();
    assert!(players.contains("List of players (4):"), "{players}");
    assert!(!players.contains("Alpha"), "{players}");
    assert!(!players.contains("Beta"), "{players}");

    let reply = f.run(&Sender::Console, "dummy destroy Alpha", 1.3).unwrap();
    assert_eq!(reply, "Done! The request affected 1 dummy!");
    assert_eq!(f.players.dummies(), [dummies[1]]);
    assert!(f.world.get(first.net_id).is_none());
    assert!(f.world.get(second.net_id).is_some());
}

#[test]
fn late_joining_observer_receives_the_existing_dummy() {
    use sl_game::firearms::ATTACHMENT_CODE_PACK;
    use sl_game::inventory::item;
    use sl_game::roles::ROLE_SYNC_INFO_PACK;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn LateBot", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    let net_id = f.players.get(dummy).unwrap().net_id;
    assert!(!f.server.has_connection(dummy));
    f.set_role(dummy, role::SCIENTIST);
    f.session.inventories_mut().unwrap().give(
        dummy,
        item::GUN_COM15,
        1,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
    );
    let before = f.session.inventories().unwrap().items(dummy);
    assert!(before.iter().any(|entry| entry.1 == item::GUN_COM15));
    f.server.flush(1.0);
    while f.server.poll_transmit().is_some() {}

    let late = 3;
    f.server.on_connected(late, 2.0);
    f.server.set_ready(late);
    f.players
        .on_add_player(&mut f.world, &mut f.server, late, 2.0)
        .unwrap();
    f.session.on_player_added(late);
    f.roles.on_player_added(late);
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 2.0);
    f.server.flush(2.0);
    assert_eq!(f.session.role(dummy).unwrap().role, role::SCIENTIST);
    assert_eq!(f.session.inventories().unwrap().items(dummy), before);
    let mut seen = false;
    let mut snapshots = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        if tx.conn != late {
            continue;
        }
        for message in mirror_proto::unbatch(&tx.data).unwrap().1 {
            if let Ok(Some(mirror_proto::Message::Spawn(spawn))) =
                mirror_proto::Message::decode(message)
                && spawn.net_id == net_id
            {
                assert!(!spawn.is_owner && !spawn.is_local_player);
                seen = true;
            }
            let (id, _) = unpack(message).unwrap();
            if id == mirror_proto::message_id(ROLE_SYNC_INFO_PACK)
                || id == mirror_proto::message_id(ATTACHMENT_CODE_PACK)
            {
                snapshots.push(id);
            }
        }
    }
    assert!(seen, "the late joiner did not receive the dummy spawn");
    assert_eq!(
        snapshots,
        [
            mirror_proto::message_id(ROLE_SYNC_INFO_PACK),
            mirror_proto::message_id(ATTACHMENT_CODE_PACK),
        ]
    );
}

#[test]
fn dummy_takes_damage_and_dies_into_spectator() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.config.spawn_protect.enabled = false;
    f.run(&Sender::Console, "dummy spawn Target", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    f.set_role(dummy, role::CLASS_D);
    let before = f.session.health(dummy).unwrap().health;
    let (outcome, dealt) = f.session.deal_damage(
        dummy,
        sl_game::damage::DamageHandler::universal(10.0, sl_game::damage::translation::UNKNOWN),
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.1,
    );
    assert!(matches!(outcome, sl_game::damage::Outcome::Damaged { .. }));
    assert_eq!(dealt, 10.0);
    assert!((f.session.health(dummy).unwrap().health - (before - 10.0)).abs() < 0.01);
    assert_eq!(f.session.role(dummy).unwrap().role, role::CLASS_D);

    let (outcome, _) = f.session.deal_damage(
        dummy,
        sl_game::damage::DamageHandler::universal(1000.0, sl_game::damage::translation::UNKNOWN),
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.2,
    );
    assert_eq!(outcome, sl_game::damage::Outcome::Death);
    assert_eq!(f.session.role(dummy).unwrap().role, role::SPECTATOR);
    assert!(f.players.is_dummy(dummy));
}

#[test]
fn dummy_candy_actions_eat_and_drop_confirm_the_bag_contents() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn CandyBot", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::CLASS_D);
    let reply = f
        .run(
            &Sender::Console,
            &format!("give {player_id} {}", item::SCP330),
            1.0,
        )
        .unwrap();
    assert!(!reply.contains("Failed"), "{reply}");
    let serial = f
        .session
        .inventory_items(dummy)
        .into_iter()
        .find_map(|(serial, kind)| (kind == item::SCP330).then_some(serial))
        .unwrap();
    let name = f
        .schema
        .enum_name("ItemType", i64::from(item::SCP330))
        .unwrap()
        .to_owned();
    let group = format!("{name}_(#{serial})");
    let equip = format!("dummy action {player_id} {group} Equip");
    assert_eq!(
        f.run(&Sender::Console, &equip, 1.1).unwrap(),
        "Action requested on 1 dummy!"
    );
    let candies = f
        .session
        .inventories()
        .unwrap()
        .candies(dummy, serial)
        .unwrap()
        .to_vec();
    assert!(!candies.is_empty());
    let candy = candies[0];
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    assert!(
        panel.contains(&format!("Scp330Bag->Eat_0_{candy:?}")),
        "{panel}"
    );
    assert!(
        panel.contains(&format!("Scp330Bag->Drop_0_{candy:?}")),
        "{panel}"
    );
    assert!(!panel.contains("UsableItem->Start"), "{panel}");

    let before = f.session.pickup_views(&f.world).len();
    let drop = format!("dummy action {player_id} {group} Scp330Bag->Drop_0_{candy:?}");
    assert_eq!(
        f.run(&Sender::Console, &drop, 1.2).unwrap(),
        "Action requested on 1 dummy!"
    );
    assert_eq!(f.session.pickup_views(&f.world).len(), before + 1);
    let remaining = f
        .session
        .inventories()
        .unwrap()
        .candies(dummy, serial)
        .map(<[_]>::len)
        .unwrap_or(0);
    assert_eq!(remaining, candies.len() - 1);

    // The eat action only starts the use; the candy disappears after the bag's use time.
    if remaining > 0 {
        let second = f
            .session
            .inventories()
            .unwrap()
            .candies(dummy, serial)
            .unwrap()[0];
        let eat = format!("dummy action {player_id} {group} Scp330Bag->Eat_0_{second:?}");
        assert_eq!(
            f.run(&Sender::Console, &eat, 1.3).unwrap(),
            "Action requested on 1 dummy!"
        );
        f.session
            .update(&f.players, &mut f.world, &mut f.server, &[], 10.0);
        let after = f
            .session
            .inventories()
            .unwrap()
            .candies(dummy, serial)
            .map(<[_]>::len)
            .unwrap_or(0);
        assert!(after < remaining, "candy was not eaten");
    }
}

#[test]
fn wave_debug_prints_the_original_field_layout() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let denied = f.run(&Sender::Player(2), "wave debug ntf", 1.0).unwrap();
    assert!(denied.contains("RespawnEvents"), "{denied}");
    assert_eq!(
        f.run(&Sender::Console, "wave debug", 1.0).unwrap(),
        "You must specify a wave to get the information from."
    );
    let expected = concat!(
        "<b>Instance:</b> NtfSpawnWave (IAnimatedWave, ILimitedWave, IAnnouncedWave)",
        "\n<b>Time Passed:</b> 0",
        "\n<b>Time Left:</b> 330",
        "\n<b>Spawns after</b> 330 <b>seconds.</b>",
        "\n<b>Timer is <u>NOT</u> paused.</b>",
        "\n<b>Wave is <u>NOT</u> ready to spawn.</b>",
        "\n<b>Wave Size:</b> 2",
        "\n<b>Wave has</b> 1 <b>tokens.</b>",
        "\n<b>Wave starts with</b> 1 <b>tokens.</b>",
        "\nFoundationStaff <b>has</b> 0 <b>points.</b>"
    );
    assert_eq!(
        f.run(&Sender::Console, "wave get NtfSpawnWave", 1.0)
            .unwrap(),
        expected
    );

    let mini = f.run(&Sender::Console, "wave g NtfMiniWave", 1.0).unwrap();
    assert!(
        mini.starts_with(
            "<b>Instance:</b> NtfMiniWave (IMiniWave, ILimitedWave, IAnimatedWave, IAnnouncedWave)"
        ),
        "{mini}"
    );
    assert!(
        mini.contains("\n<b>Spawns after</b> 150 <b>seconds.</b>"),
        "{mini}"
    );
    // A miniwave starts without a token, so its timer reads as paused/out of respawns.
    assert!(
        mini.contains("\n<b>Timer <u>IS</u> paused for</b> 0<b>.</b>"),
        "{mini}"
    );
    assert!(mini.contains("\n<b>Wave Size:</b> 1"), "{mini}");
    assert!(
        mini.contains("\n<b>Wave has</b> 0 <b>tokens.</b>"),
        "{mini}"
    );
    assert!(
        mini.contains("\n<b>Wave starts with</b> 0 <b>tokens.</b>"),
        "{mini}"
    );
    assert!(!mini.contains("<b>points.</b>"), "{mini}");

    // The class-name substring match can return more than one wave.
    let both = f.run(&Sender::Console, "wave debug spawn", 1.0).unwrap();
    let blocks: Vec<_> = both.split("\n\n").collect();
    assert_eq!(blocks.len(), 2, "{both}");
    assert!(
        blocks[0].starts_with("<b>Instance:</b> NtfSpawnWave"),
        "{both}"
    );
    assert!(
        blocks[1].starts_with("<b>Instance:</b> ChaosSpawnWave"),
        "{both}"
    );
    assert_eq!(f.run(&Sender::Console, "wave debug none", 1.0).unwrap(), "");
}

#[test]
fn wave_set_changes_timers_tokens_pause_and_influence() {
    use sl_game::respawn::Wave;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let denied = f
        .run(&Sender::Player(2), "wave set ntf timer 5", 1.0)
        .unwrap();
    assert!(denied.contains("RespawnEvents"), "{denied}");
    let syntax = |context: &str| {
        format!(
            "{context}. The correct syntax is \"wave set <wave> <flag> <value>\". Available flags:\n- Pause\n- Timer\n- Tokens\n- Trigger\n- None"
        )
    };
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf timer", 1.0).unwrap(),
        syntax("Not enough arguments")
    );
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf bogus 1", 1.0)
            .unwrap(),
        syntax("Specified flag does not exist")
    );
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf spawn 1", 1.0)
            .unwrap(),
        syntax("Specified flag has no specified action")
    );
    assert_eq!(
        f.run(&Sender::Console, "wave set unknown timer 5", 1.0)
            .unwrap(),
        syntax("No wave was found")
    );
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf timer abc", 1.0)
            .unwrap(),
        syntax("No wave was found")
    );

    assert_eq!(
        f.run(&Sender::Console, "wave set ntf timer 100", 1.0)
            .unwrap(),
        "Set NtfSpawnWave's Timer to 100."
    );
    assert_eq!(f.session.wave_debug(Wave::Ntf, 1.0).elapsed, 100.0);
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf timer +50", 1.0)
            .unwrap(),
        "Set NtfSpawnWave's Timer to +50."
    );
    assert_eq!(f.session.wave_debug(Wave::Ntf, 1.0).elapsed, 150.0);
    f.run(&Sender::Console, "wave set ntf timer -20", 1.0)
        .unwrap();
    assert_eq!(f.session.wave_debug(Wave::Ntf, 1.0).elapsed, 130.0);
    assert_eq!(
        f.run(&Sender::Console, "wave set ci tokens 3", 1.0)
            .unwrap(),
        "Set ChaosSpawnWave's Tokens to 3."
    );
    assert_eq!(f.session.wave_debug(Wave::Chaos, 1.0).tokens, 3);
    f.run(&Sender::Console, "wave set ci tokens -1", 1.0)
        .unwrap();
    assert_eq!(f.session.wave_debug(Wave::Chaos, 1.0).tokens, 2);
    f.run(&Sender::Console, "wave set ci tokens -99", 1.0)
        .unwrap();
    assert_eq!(f.session.wave_debug(Wave::Chaos, 1.0).tokens, 0);
    // Enum.TryParse also accepts the numeric flag value.
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf 8 4", 1.0).unwrap(),
        "Set NtfSpawnWave's Tokens to 4."
    );
    assert_eq!(f.session.wave_debug(Wave::Ntf, 1.0).tokens, 4);

    assert_eq!(
        f.run(&Sender::Console, "wave set ntf pause 10", 1.0)
            .unwrap(),
        "Set NtfSpawnWave's Pause to 10."
    );
    let paused = f.session.wave_debug(Wave::Ntf, 1.0);
    assert_eq!(paused.pause_time_left, 10.0);
    assert!(paused.paused);
    assert!(!f.session.wave_debug(Wave::Ntf, 12.0).paused);
    assert_eq!(f.session.wave_debug(Wave::Ntf, 12.0).pause_time_left, 0.0);
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf influence 5", 1.0)
            .unwrap(),
        "Set NtfSpawnWave's None to 5."
    );
    assert_eq!(f.session.wave_debug(Wave::Ntf, 1.0).influence, 5.0);
    f.run(&Sender::Console, "wave set ntf influence +2.5", 1.0)
        .unwrap();
    assert_eq!(f.session.wave_debug(Wave::Ntf, 1.0).influence, 7.5);
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf trigger now", 1.0)
            .unwrap(),
        "Set NtfSpawnWave's Trigger to now."
    );
    assert_eq!(
        f.run(&Sender::Console, "wave set minintf tokens 1", 1.0)
            .unwrap(),
        "Set NtfMiniWave's Tokens to 1."
    );
    assert!(!f.session.wave_debug(Wave::NtfMini, 1.0).paused);

    // Every change is broadcast immediately to the ready clients.
    f.server.flush(1.0);
    let mut receivers = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        for message in mirror_proto::unbatch(&tx.data).unwrap().1 {
            let Ok((id, payload)) = mirror_proto::unpack(message) else {
                continue;
            };
            if id != mirror_proto::message_id(sl_game::respawn::WAVE_UPDATE) {
                continue;
            }
            let mut reader = mirror_proto::NetworkReader::new(payload);
            if reader.read_i32().unwrap() == Wave::NtfMini as i32
                && reader.read_u8().unwrap() == 8
                && reader.read_i32().unwrap() == 1
            {
                receivers.push(tx.conn);
            }
        }
    }
    receivers.sort_unstable();
    assert_eq!(receivers, [1, 2]);
}

#[test]
fn forcerole_tutorial_is_not_reassigned_by_a_spawn_wave() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let conn = 2;
    // RA addresses the visible player id, which starts at 2 because the host occupies id 1.
    let player_id = f.players.get(conn).unwrap().player_id;
    assert_eq!(f.session.role(conn).unwrap().role, role::SPECTATOR);
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {player_id} Tutorial"),
            1.0,
        )
        .unwrap();
    assert!(reply.contains("Tutorial"), "{reply}");
    assert_eq!(f.session.role(conn).unwrap().role, role::TUTORIAL);

    // `WaveSpawner.CanBeSpawned` only accepts spectators; an alive Tutorial must not become
    // Chaos even when several waves are forced in a row.
    assert_eq!(
        f.run(&Sender::Console, "wave spawn chaos true", 1.1)
            .unwrap(),
        "Action completed, ChaosSpawnWave was force spawned."
    );
    assert_eq!(f.session.role(conn).unwrap().role, role::TUTORIAL);
    assert_eq!(
        f.run(&Sender::Console, "wave spawn ntf true", 1.2).unwrap(),
        "Action completed, NtfSpawnWave was force spawned."
    );
    assert_eq!(f.session.role(conn).unwrap().role, role::TUTORIAL);
    // Assigning the same role again is idempotent.
    let reply = f
        .run(&Sender::Console, &format!("forcerole {player_id} 14"), 1.3)
        .unwrap();
    assert!(reply.contains("Tutorial"), "{reply}");
    assert_eq!(f.session.role(conn).unwrap().role, role::TUTORIAL);
}

#[test]
fn dummy_action_catalogue_keeps_each_item_block_before_movement_groups() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn OrderBot", 1.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::CLASS_D);
    for kind in [item::MEDKIT, item::COIN] {
        let reply = f
            .run(&Sender::Console, &format!("give {player_id} {kind}"), 1.0)
            .unwrap();
        assert!(!reply.contains("Failed"), "{reply}");
    }
    f.session.update_dummy_keys(&f.players, 1.1);

    let medkit = f
        .schema
        .enum_name("ItemType", i64::from(item::MEDKIT))
        .unwrap()
        .to_owned();
    let coin = f
        .schema
        .enum_name("ItemType", i64::from(item::COIN))
        .unwrap()
        .to_owned();
    let items = f.session.inventory_items(dummy);
    let serial = items
        .iter()
        .find(|(_, kind)| *kind == item::MEDKIT)
        .unwrap()
        .0;
    let coin_serial = items
        .iter()
        .find(|(_, kind)| *kind == item::COIN)
        .unwrap()
        .0;
    let actions = f.session.dummy_actions(dummy);
    let groups: Vec<&str> = actions
        .iter()
        .filter(|(_, _, category)| *category)
        .map(|(group, _, _)| group.as_str())
        .collect();
    // Original `Inventory.PopulateDummyActions`: serial block, then the `(ANY)` block, for
    // every item in insertion order, before `PlayerRoleManager`'s movement groups.
    assert_eq!(groups[0], format!("{medkit} (#{serial})"));
    assert_eq!(groups[1], format!("{medkit} (ANY)"));
    assert_eq!(groups[2], format!("{coin} (#{coin_serial})"));
    assert_eq!(groups[3], format!("{coin} (ANY)"));
    let movement = groups
        .iter()
        .position(|group| *group == "MouseLook")
        .expect("movement groups are last");
    assert!(movement > 3, "{groups:?}");
    assert!(
        !groups
            .iter()
            .any(|group| group.contains("Radios") || group.contains("Weapons")),
        "the original has no aggregate radio/weapon groups: {groups:?}"
    );
}

#[test]
fn timed_chaos_waves_hold_spectators_and_all_clocks_until_distinct_deadlines() {
    use sl_game::respawn::Wave;

    // PB1 WaveManager gates Spawn on IsAnimationPlaying and pauses every timer
    // for the active wave's AnimationDuration, not a shared Chaos duration.
    for (wave, name, duration, assigned) in [
        (Wave::Chaos, "chaos", 15.5_f32, role::CHAOS_RIFLEMAN),
        (Wave::ChaosMini, "minici", 13.49_f32, role::CHAOS_MARAUDER),
    ] {
        let Some(mut f) = fixture() else {
            strict_fixture_missing!();
            return;
        };
        f.session.config.team_queue = "1".into();
        let ready = [(1, "ID_1".to_owned()), (2, "ID_2".to_owned())];
        let tick = |f: &mut Fixture, now| {
            f.session
                .update(&f.players, &mut f.world, &mut f.server, &ready, now);
        };
        assert!(f.session.force_start(&mut f.world, 0.0));
        tick(&mut f, 1.0);
        f.session.set_role(
            2,
            role::SPECTATOR,
            &f.players,
            &mut f.world,
            &mut f.server,
            1.0,
            &mut rand::thread_rng(),
        );

        // Only prime the clocks via RA. Do not force a spawn or play an animation.
        let elapsed = f.session.wave_debug(wave, 1.0).interval - 1.0;
        for setting in ["tokens 1".to_owned(), format!("timer {elapsed}")] {
            let cmd = format!("wave set {name} {setting}");
            let reply = f.run(&Sender::Console, &cmd, 1.0).unwrap();
            assert!(reply.starts_with("Set "), "{cmd}: {reply}");
        }
        tick(&mut f, 2.0);
        let arrival = 2.0 + f64::from(duration);
        for clock in Wave::ALL {
            assert_eq!(
                f.session.wave_debug(clock, 2.0).pause_time_left,
                f64::from(duration),
                "{wave:?} triggered: {clock:?}"
            );
        }
        tick(&mut f, arrival.next_down());
        assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
        assert_eq!(f.session.wave_debug(wave, arrival).tokens, 1);
        tick(&mut f, arrival);
        assert_eq!(f.session.role(2).unwrap().role, assigned);
        assert_eq!(f.session.wave_debug(wave, arrival).tokens, 0);
    }
}

#[test]
fn timed_miniwaves_use_quarter_of_hub_count_rounded_up() {
    use sl_game::respawn::Wave;

    // PB1 uses ceil(AllHubs.Count * 0.25), including the dedicated placeholder.
    // Eight remote hubs plus the placeholder give three places; using 20%
    // or counting only the eight remote hubs would give just two.
    for (wave, name, special, regular) in [
        (
            Wave::NtfMini,
            "minintf",
            role::NTF_SERGEANT,
            role::NTF_PRIVATE,
        ),
        (
            Wave::ChaosMini,
            "minici",
            role::CHAOS_MARAUDER,
            role::CHAOS_RIFLEMAN,
        ),
    ] {
        let Some(mut f) = fixture() else {
            strict_fixture_missing!();
            return;
        };
        assert!(f.players.host().is_some());
        for conn in 3..=8 {
            f.server.on_connected(conn, 0.0);
            f.server.set_ready(conn);
            f.players
                .on_add_player(&mut f.world, &mut f.server, conn, 0.0)
                .unwrap()
                .unwrap();
            f.session.on_player_added(conn);
            f.join_order.push(conn);
        }
        let ready: Vec<_> = f
            .join_order
            .iter()
            .map(|&conn| (conn, format!("ID_{conn}")))
            .collect();
        assert_eq!(ready.len(), 8);
        let tick = |f: &mut Fixture, now| {
            f.session
                .update(&f.players, &mut f.world, &mut f.server, &ready, now);
        };
        f.session.config.team_queue = "1".into();
        assert!(f.session.force_start(&mut f.world, 0.0));
        tick(&mut f, 1.0);

        let spectators = [5, 6, 7, 8];
        for conn in spectators {
            f.session.set_role(
                conn,
                role::SPECTATOR,
                &f.players,
                &mut f.world,
                &mut f.server,
                1.0,
                &mut rand::thread_rng(),
            );
        }
        assert_eq!(
            ready
                .iter()
                .filter(|&(conn, _)| f.session.role(*conn).unwrap().role == role::SPECTATOR)
                .count(),
            4
        );

        // Prime only the timer and token; the normal update must choose and
        // spawn the wave. Rank order is deliberately irrelevant to the count.
        let elapsed = f.session.wave_debug(wave, 1.0).interval - 1.0;
        for setting in ["tokens 1".to_owned(), format!("timer {elapsed}")] {
            let cmd = format!("wave set {name} {setting}");
            let reply = f.run(&Sender::Console, &cmd, 1.0).unwrap();
            assert!(reply.starts_with("Set "), "{cmd}: {reply}");
        }
        tick(&mut f, 2.0);
        tick(&mut f, 3.0);
        assert!(
            spectators
                .iter()
                .all(|&conn| f.session.role(conn).unwrap().role == role::SPECTATOR)
        );
        tick(&mut f, 22.0);

        let assigned = spectators.map(|conn| f.session.role(conn).unwrap().role);
        assert_eq!(assigned.iter().filter(|&&id| id == special).count(), 1);
        assert_eq!(assigned.iter().filter(|&&id| id == regular).count(), 2);
        assert_eq!(
            assigned.iter().filter(|&&id| id == role::SPECTATOR).count(),
            1
        );
        let summary = f.session.wave_debug(wave, 22.0);
        assert_eq!(summary.max_size, 3);
        assert_eq!(summary.tokens, 0);
    }
}

#[test]
fn miniwave_priority_requires_exact_previous_team() {
    use sl_game::respawn::Wave;

    // PB1 WaveSpawner.CalculatePriority uses the same selector for both sizes.
    // Two spectators plus the host at 25% leave one seat. The older spectator
    // leads by one point (15 s): more than the jitter (0.25), less than the
    // exact-team bonus (3). An allied civilian must not receive that bonus.
    for wave in Wave::ALL {
        let (older, civilian, teammate) = match wave {
            Wave::Ntf | Wave::NtfMini => (role::CLASS_D, role::SCIENTIST, role::FACILITY_GUARD),
            Wave::Chaos | Wave::ChaosMini => (role::SCIENTIST, role::CLASS_D, role::CHAOS_RIFLEMAN),
        };
        let assigned = match wave {
            Wave::Ntf => role::NTF_PRIVATE,
            Wave::NtfMini => role::NTF_SERGEANT,
            Wave::Chaos => role::CHAOS_RIFLEMAN,
            Wave::ChaosMini => role::CHAOS_MARAUDER,
        };
        for (younger, winner, waiting) in [(civilian, 1, 2), (teammate, 2, 1)] {
            let Some(mut f) = fixture() else {
                strict_fixture_missing!();
                return;
            };
            f.session.configure_waves([true; 4], [0.25; 2]);
            f.set_role(1, older);
            f.set_role(2, younger);
            assert_eq!(f.session.role(1).unwrap().role, older);
            assert_eq!(f.session.role(2).unwrap().role, younger);
            for (conn, start) in [(1, 1.0), (2, 16.0)] {
                f.session.set_role(
                    conn,
                    role::SPECTATOR,
                    &f.players,
                    &mut f.world,
                    &mut f.server,
                    start,
                    &mut rand::thread_rng(),
                );
                assert_eq!(f.session.role(conn).unwrap().role, role::SPECTATOR);
            }
            assert_eq!(f.session.wave_debug(wave, 31.0).max_size, 1);
            let spawned = f.session.force_spawn_wave(
                wave,
                &f.players,
                &mut f.world,
                &mut f.server,
                &[(1, "ID_1".into()), (2, "ID_2".into())],
                31.0,
            );
            assert_eq!(spawned, 1);
            assert_eq!(
                f.session.role(winner).unwrap().role,
                assigned,
                "{wave:?}, previous role {younger}"
            );
            assert_eq!(f.session.role(waiting).unwrap().role, role::SPECTATOR);
        }
    }
}

#[test]
fn wave_spawn_true_force_spawns_and_updates_the_timer_bookkeeping() {
    use sl_game::respawn::Wave;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.server.flush(1.0);
    while f.server.poll_transmit().is_some() {}
    assert_eq!(
        f.run(&Sender::Console, "wave spawn ntf true", 1.1).unwrap(),
        "Action completed, NtfSpawnWave was force spawned."
    );
    // Player 2 was the only spectator and becomes an NTF private immediately.
    assert_eq!(f.session.role(2).unwrap().role, role::NTF_PRIVATE);
    let ntf = f.session.wave_debug(Wave::Ntf, 1.1);
    assert_eq!(ntf.tokens, 0);
    assert_eq!(ntf.elapsed, 0.0);
    // TimeBasedWave.OnAnyWaveSpawned adds 10 seconds per spawned player.
    assert_eq!(ntf.interval, 340.0);
    // SpawnableWaveBase.OnWaveSpawned resets every primary timer.
    assert_eq!(f.session.wave_debug(Wave::Chaos, 1.1).elapsed, 0.0);

    f.server.flush(1.1);
    let mut receivers = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        for message in mirror_proto::unbatch(&tx.data).unwrap().1 {
            let Ok((id, payload)) = mirror_proto::unpack(message) else {
                continue;
            };
            if id != mirror_proto::message_id(sl_game::respawn::WAVE_UPDATE) {
                continue;
            }
            let mut reader = mirror_proto::NetworkReader::new(payload);
            if reader.read_i32().unwrap() == Wave::Ntf as i32 && reader.read_u8().unwrap() & 16 != 0
            {
                receivers.push(tx.conn);
            }
        }
    }
    receivers.sort_unstable();
    assert_eq!(receivers, [1, 2]);

    // A forced spawn has no spectator/token guard, as WaveManager.Spawn has none.
    assert_eq!(
        f.run(&Sender::Console, "wave spawn chaos true", 1.2)
            .unwrap(),
        "Action completed, ChaosSpawnWave was force spawned."
    );
    assert_eq!(f.session.wave_debug(Wave::Chaos, 1.2).tokens, 0);
    // A forced miniwave spawn unlocks and immediately spends its token, so it stays at zero.
    assert_eq!(
        f.run(&Sender::Console, "wave spawn minintf true", 1.3)
            .unwrap(),
        "Action completed, NtfMiniWave was force spawned."
    );
    let mini = f.session.wave_debug(Wave::NtfMini, 1.3);
    assert_eq!(mini.tokens, 0);
    // MiniWaveBase.OnAnyWaveSpawned subtracts the 60-second penalty from the main wave.
    assert_eq!(f.session.wave_debug(Wave::Ntf, 1.3).elapsed, -60.0);
    assert_eq!(
        f.run(&Sender::Console, "wave spawn chaos false", 1.4)
            .unwrap(),
        "Action completed, ChaosSpawnWave was spawned."
    );
}

#[test]
fn subscribe_and_unsubscribe_manage_live_feeds() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    for command in ["subscribe", "unsubscribe"] {
        assert_eq!(
            f.run(&Sender::Console, command, 1.0).unwrap(),
            format!("Usage: {command} <feed>\nAvailable feeds: console/log/all")
        );
    }
    let denied = f.run(&Sender::Player(2), "subscribe log", 1.0).unwrap();
    assert!(denied.contains("ServerLogLiveFeed"), "{denied}");
    assert_eq!(
        f.run(&Sender::Console, "subscribe nope", 1.0).unwrap(),
        "Invalid feed name."
    );
    assert_eq!(
        f.run(&Sender::Console, "unsubscribe nope", 1.0).unwrap(),
        "Invalid feed name."
    );

    // The server console cannot receive its own console feed but can hold the log feed.
    assert_eq!(
        f.run(&Sender::Console, "subscribe console", 1.0).unwrap(),
        "Console feed is not available for server or client console."
    );
    assert_eq!(
        f.run(&Sender::Console, "subscribe all", 1.0).unwrap(),
        "Console feed is not available for server or client console."
    );
    assert_eq!(
        f.run(&Sender::Console, "subscribe log", 1.0).unwrap(),
        "Subscribed to log feed."
    );
    assert!(f.requests.log_feed_console);
    assert_eq!(
        f.run(&Sender::Console, "sub log", 1.0).unwrap(),
        "You are already subscribed to this feed."
    );
    assert_eq!(
        f.run(&Sender::Console, "unsub log", 1.0).unwrap(),
        "Unsubscribed from log feed."
    );
    assert!(!f.requests.log_feed_console);
    assert_eq!(
        f.run(&Sender::Console, "unsubscribe log", 1.0).unwrap(),
        "You are not subscribed to that feed."
    );

    f.roles.get_mut(1).unwrap().permissions |=
        perm::SERVER_LOG_LIVE_FEED | perm::SERVER_CONSOLE_COMMANDS;
    assert_eq!(
        f.run(&Sender::Player(1), "subscribe console", 1.0).unwrap(),
        "Subscribed to console feed."
    );
    assert!(f.requests.console_feed_players.contains(&1));
    assert_eq!(
        f.run(&Sender::Player(1), "subscribe console", 1.0).unwrap(),
        "You are already subscribed to this feed."
    );
    assert_eq!(
        f.run(&Sender::Player(1), "subscribe log", 1.0).unwrap(),
        "Subscribed to log feed."
    );
    assert_eq!(
        f.run(&Sender::Player(1), "subscribe all", 1.0).unwrap(),
        "Subscribed to all feeds."
    );
    assert!(f.requests.console_feed_players.contains(&1));
    assert!(f.requests.log_feed_players.contains(&1));
    assert_eq!(
        f.run(&Sender::Player(1), "unsubscribe all", 1.0).unwrap(),
        "Unsubscribed from all feeds."
    );
    assert!(!f.requests.console_feed_players.contains(&1));
    assert!(!f.requests.log_feed_players.contains(&1));

    // The console feed needs ServerConsoleCommands in addition to ServerLogLiveFeed.
    f.roles.get_mut(1).unwrap().permissions = perm::SERVER_LOG_LIVE_FEED;
    let response = f.run(&Sender::Player(1), "subscribe console", 1.0).unwrap();
    assert!(response.contains("ServerConsoleCommands"), "{response}");
    // Unsubscribe has no permission check in the original.
    assert_eq!(
        f.run(&Sender::Player(2), "unsubscribe all", 1.0).unwrap(),
        "Unsubscribed from all feeds."
    );
}

#[test]
fn query_feeds_share_the_handshake_subscription_state() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let id = QueryClientId(99);
    let sender = Sender::Query(QuerySender {
        client: id,
        sender_id: "bot (127.0.0.1:1234)".to_owned(),
        permissions: perm::SERVER_LOG_LIVE_FEED | perm::SERVER_CONSOLE_COMMANDS,
        kick_power: 255,
        flags: ClientFlags::NONE,
    });
    {
        // A handshake with both subscribe flags adds to the same map the commands use.
        let mut feeds = f.requests.query_feeds.lock().unwrap();
        assert!(feeds.add(id, false));
        assert!(feeds.add(id, true));
    }
    assert_eq!(
        f.run(&sender, "subscribe log", 1.0).unwrap(),
        "You are already subscribed to this feed."
    );
    assert_eq!(
        f.run(&sender, "unsubscribe log", 1.0).unwrap(),
        "Unsubscribed from log feed."
    );
    {
        let feeds = f.requests.query_feeds.lock().unwrap();
        assert!(feeds.since(id, true).is_none());
        assert!(feeds.since(id, false).is_some());
    }
    assert_eq!(
        f.run(&sender, "unsub all", 1.0).unwrap(),
        "Unsubscribed from all feeds."
    );
    let feeds = f.requests.query_feeds.lock().unwrap();
    assert!(feeds.since(id, true).is_none());
    assert!(feeds.since(id, false).is_none());
}

#[test]
fn execute_as_uses_full_perm_for_console_and_sender_permissions_for_players() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    // `PermissionsHandler.FullPerm` is the OR of every registered permission, independent of
    // the group config: the console keeps all of the target's rights.
    f.data.permissions = PermissionsHandler::from_text("Members:\nRoles:\n");
    assert_ne!(f.data.permissions.full_perm(), 0);
    assert_eq!(
        f.data.permissions.full_perm() & perm::SERVER_CONFIGS,
        perm::SERVER_CONFIGS
    );
    let target = f.players.get(2).unwrap().player_id.to_string();
    f.roles.get_mut(2).unwrap().permissions = perm::SERVER_CONFIGS;
    f.session.config.friendly_fire = false;
    let as_target = |command: &str| format!("executeas {target} {command}");
    assert_eq!(
        f.run(
            &Sender::Console,
            &as_target("setconfig FRIENDLY_FIRE true"),
            1.0
        )
        .unwrap(),
        "Done! The request affected 1 player!"
    );
    assert!(f.session.config.friendly_fire);
    assert_eq!(f.roles.get(2).unwrap().permissions, perm::SERVER_CONFIGS);

    // A player sender needs ExecuteAs even to attempt the substitution.
    f.session.config.friendly_fire = false;
    let denied = f
        .run(&Sender::Player(1), &as_target("players"), 1.0)
        .unwrap();
    assert!(denied.contains("ExecuteAs"), "{denied}");
    assert!(!f.session.config.friendly_fire);

    // With ExecuteAs but without ServerConfigs the target's mask is cut down for the nested
    // command, so setconfig is refused; the original permissions are restored afterwards.
    f.roles.get_mut(1).unwrap().permissions |= perm::EXECUTE_AS;
    assert_eq!(
        f.run(
            &Sender::Player(1),
            &as_target("setconfig FRIENDLY_FIRE true"),
            1.0
        )
        .unwrap(),
        "Done! The request affected 1 player!"
    );
    assert!(!f.session.config.friendly_fire);
    assert_eq!(f.roles.get(2).unwrap().permissions, perm::SERVER_CONFIGS);

    // Granting the sender ServerConfigs makes the nested command succeed.
    f.roles.get_mut(1).unwrap().permissions |= perm::SERVER_CONFIGS;
    assert_eq!(
        f.run(
            &Sender::Player(1),
            &as_target("setconfig FRIENDLY_FIRE true"),
            1.0
        )
        .unwrap(),
        "Done! The request affected 1 player!"
    );
    assert!(f.session.config.friendly_fire);
    assert_eq!(f.roles.get(2).unwrap().permissions, perm::SERVER_CONFIGS);
}

#[test]
fn elevator_aliases_match_the_original_command() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let canonical = f.run(&Sender::Console, "elevator list", 1.0).unwrap();
    for alias in ["lift", "elev", "el", "lt"] {
        assert_eq!(
            f.run(&Sender::Console, &format!("{alias} list"), 1.0)
                .unwrap(),
            canonical,
            "alias {alias}"
        );
    }
}

#[test]
fn line_setduration_follows_float_tryparse() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    assert_eq!(
        f.run(&Sender::Console, "line setduration NaN", 1.0)
            .unwrap(),
        "<color=white>The drawable line system now has a default duration of <b>NaNs</b>.</color>"
    );
    assert!(
        f.session
            .drawable_lines
            .duration_override
            .is_some_and(f32::is_nan)
    );
    assert_eq!(
        f.run(&Sender::Console, "line setduration 0", 1.0).unwrap(),
        "Duration override value has been reset."
    );
    assert!(f.session.drawable_lines.duration_override.is_none());
}

#[test]
fn line_test_uses_unity_vector3_fixed_two_format() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let response = f.run(&Sender::Player(1), "line t", 1.0).unwrap();
    let points = response
        .strip_prefix("Drawn a line between ")
        .and_then(|s| s.strip_suffix("."))
        .unwrap();
    let mut count = 0;
    for point in points.split(" and ") {
        let vector = point
            .trim_start_matches('(')
            .split(')')
            .next()
            .unwrap_or(point);
        for number in vector.split(", ") {
            assert_eq!(
                number.split('.').nth(1).map(str::len),
                Some(2),
                "not F2: {response}"
            );
            count += 1;
        }
    }
    assert_eq!(count, 6, "{response}");
}

#[test]
fn friendly_fire_detector_usage_names_the_invoked_alias() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    assert_eq!(
        f.run(&Sender::Console, "ffd", 1.0).unwrap(),
        "To execute this command provide at least 1 argument!\nUsage: ffd [Player ID or Name/status/pause/unpause>] "
    );
    assert_eq!(
        f.run(&Sender::Console, "ffd nobody-here", 1.0).unwrap(),
        "FFD command requires exact one selected player, not an array of players!"
    );
}

#[test]
#[allow(clippy::arc_with_non_send_sync)]
fn config_value_reads_raw_keys_and_blocks_only_the_query_passwords() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.info.gameplay_config = Some(Arc::new(sl_admin::YamlConfig::from_text(
        "foo: bar\ncase_sensitive: yes\n",
    )));
    assert_eq!(
        f.run(&Sender::Console, "config value foo", 1.0).unwrap(),
        "The value of <i>'foo'</i> is: bar"
    );
    assert_eq!(
        f.run(&Sender::Console, "cfg val case_sensitive", 1.0)
            .unwrap(),
        "The value of <i>'case_sensitive'</i> is: yes"
    );
    for key in [
        "query_administrator_password",
        "administrator_query_password",
    ] {
        assert_eq!(
            f.run(&Sender::Console, &format!("config value {key}"), 1.0)
                .unwrap(),
            "You can't read value of this config key for security reasons."
        );
    }
    assert_eq!(
        f.run(&Sender::Console, "config value PASSWORD", 1.0)
            .unwrap(),
        "Key <i>'PASSWORD'</i> is not present in the config!"
    );
    assert_eq!(
        f.run(&Sender::Console, "config value", 1.0).unwrap(),
        "Please specify the config key!"
    );
}

#[test]
fn config_path_has_the_platform_separator_and_honours_the_override() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let root = std::env::temp_dir().join(format!("slrusted-config-path-{}", std::process::id()));
    let default = sl_admin::AdminPaths::new(&root, 7777);
    f.data.paths = Some(default.clone());
    let expected = format!(
        "Configuration file path: <i>{}</i>",
        default.config_display()
    );
    assert_eq!(
        f.run(&Sender::Console, "config path", 1.0).unwrap(),
        expected
    );
    assert!(
        default
            .config_display()
            .ends_with(std::path::MAIN_SEPARATOR)
    );

    let mut overridden = default;
    overridden.set_config_folder(Path::new(&format!("{}\\", root.join("custom").display())));
    let expected = format!(
        "Configuration file path: <i>{}</i>",
        overridden.config_display()
    );
    f.data.paths = Some(overridden);
    assert_eq!(
        f.run(&Sender::Console, "config path", 1.0).unwrap(),
        expected
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_open_requires_the_server_console_and_an_existing_gameplay_file() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let root = std::env::temp_dir().join(format!("slrusted-config-open-{}", std::process::id()));
    let paths = sl_admin::AdminPaths::new(&root, 7777);
    std::fs::create_dir_all(&paths.config).unwrap();
    f.data.paths = Some(paths.clone());

    assert_eq!(
        f.run(&Sender::Player(1), "config open", 1.0).unwrap(),
        "This command can only be executed from the server or client console."
    );
    assert_eq!(
        f.run(&Sender::Console, "config open", 1.0).unwrap(),
        "Config file not found!"
    );
    std::fs::write(paths.config.join("config_gameplay.txt"), "foo: bar\n").unwrap();
    assert_eq!(
        f.run(&Sender::Console, "cfg op", 1.0).unwrap(),
        "Config file opened."
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn remoteconsole_usage_and_arguments_keep_the_alias_and_trailing_space() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    assert_eq!(
        f.run(&Sender::Console, "rcon", 1.0).unwrap(),
        "To execute this command provide at least 1 argument!\nUsage: rcon [Command] "
    );
    f.requests.logs.clear();
    assert_eq!(
        f.run(&Sender::Console, "sudo lenny now", 1.0).unwrap(),
        "Command \"lenny now \" executed in server console!"
    );
    let logs = f
        .data
        .logs
        .queued()
        .last()
        .map(|entry| entry.content.clone())
        .unwrap_or_default();
    assert_eq!(
        logs,
        "SERVER CONSOLE executed command as server console: lenny now ."
    );
}

#[test]
fn remoteconsole_honours_the_central_server_config_flag() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let denied = f.run(&Sender::Console, "rcon !grant", 1.0).unwrap();
    assert_eq!(
        denied,
        "Running central server commands in Remote Admin is disabled in RA config file!"
    );

    f.data.permissions = PermissionsHandler::from_text(
        "allow_central_server_commands_as_ServerConsoleCommands: true\n",
    );
    let allowed = f.run(&Sender::Console, "rcon !grant", 1.0).unwrap();
    assert_eq!(allowed, "Command \"!grant \" executed in server console!");
}

#[test]
fn externallookup_honours_disabled_urlonly_and_fullauth_modes() {
    use sl_admin::permissions::perm as ra_perm;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let required = ra_perm::BANNING_UP_TO_DAY
        | ra_perm::LONG_TERM_BANNING
        | ra_perm::SET_GROUP
        | ra_perm::PLAYERS_MANAGEMENT
        | ra_perm::PERMISSIONS_MANAGEMENT
        | ra_perm::VIEW_HIDDEN_BADGES
        | ra_perm::PLAYER_SENSITIVE_DATA_ACCESS
        | ra_perm::VIEW_HIDDEN_GLOBAL_BADGES;
    f.roles.get_mut(1).unwrap().permissions |= required;

    assert_eq!(
        f.run(&Sender::Console, "externallookup", 1.0).unwrap(),
        "This command can only be executed by players!"
    );
    assert!(
        f.run(&Sender::Player(2), "externallookup", 1.0)
            .unwrap()
            .contains("You don't have permissions")
    );
    assert_eq!(
        f.run(&Sender::Player(1), "externallookup 999", 1.0)
            .unwrap(),
        "Invalid player id!"
    );
    assert_eq!(
        f.run(&Sender::Player(1), "externallookup", 1.0).unwrap(),
        "Invalid mode or command disabled via config."
    );

    f.data.permissions = PermissionsHandler::from_text(
        "external_player_lookup_mode: urlonly\nexternal_player_lookup_url: https://lookup.example/\n",
    );
    let id = f.players.get(1).unwrap().player_id;
    assert_eq!(
        f.run(&Sender::Player(1), &format!("externallookup {id}"), 1.0)
            .unwrap(),
        "Lookup success!"
    );

    f.data.permissions = PermissionsHandler::from_text("external_player_lookup_mode: fullauth\n");
    assert_eq!(
        f.run(&Sender::Player(1), "externallookup", 1.0).unwrap(),
        "Initiated communication with external server."
    );
}

#[test]
fn game_console_id_reports_that_the_console_has_no_player() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    assert_eq!(
        f.console("id"),
        vec!["You must join a server to execute this command.".to_owned()]
    );
}

#[test]
fn pb1_ridlist_uses_room_enum_names_for_the_live_roster() {
    let mut f = fixture().expect("required PB1 diagnostic fixtures");
    assert_eq!(f.console("ridlist"), vec!["There are no rooms!".to_owned()]);
    let facility = sl_mapgen::Facility {
        rooms: [44, 35, 0, 42, 44, 47, 77]
            .into_iter()
            .enumerate()
            .map(|(index, name)| sl_mapgen::SpawnedRoom {
                room: format!("fixture_{index}"),
                prefab: format!("fixture_{index}"),
                name,
                shape: 0,
                zone: 0,
                position: [index as f32 * 15.0, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                world_bounds: None,
                cullable: false,
                not_aligned_with_grid: false,
                additional_preculling_points: Vec::new(),
                duplicate_id: 0,
                coords: None,
                identities: Vec::new(),
            })
            .collect(),
        ..Default::default()
    };
    f.session.set_rooms(sl_game::zones::Rooms::new(&facility));
    let report = "--- RID List ---\n- SzExterior (1)\n- LczCheckpointC (1)\n- LczGreenhouse2 (2)\n- SzCassie (1)\n- 77 (1)";
    assert_eq!(f.console("ridlist"), [report]);
    assert_eq!(f.console("rids"), [report]);
}

#[test]
fn pb1_roomtp_aliases_reach_the_generated_nested_gate_b_with_the_same_permission() {
    let mut f = fixture().expect("required PB1 command fixtures");
    let mapgen = MapGenData::load(scp_fixtures::root().join("world/mapgen.json")).unwrap();
    let facility = MapGenerator::new(&mapgen).unwrap().generate(424242);
    assert_eq!(
        f.schema.enum_value("MapGeneration.RoomName", "SzGateB"),
        Some(46)
    );
    let ids = facility.room_identifiers(&mapgen);
    let mut matching = ids.iter().filter(|room| room.name == 46);
    let gate_b = matching.next().expect("one PB1 SzGateB identifier");
    assert!(gate_b.nested);
    assert!(matching.next().is_none());
    let exterior = facility
        .rooms
        .iter()
        .find(|room| room.name == 35)
        .expect("generated exterior");

    let above = |[x, y, z]: [f32; 3]| [x, y + 1.0, z];
    let gate_destination = above(gate_b.position);
    let exterior_destination = above(exterior.position);
    assert_ne!(gate_destination, exterior_destination);
    f.session.set_rooms(
        sl_game::zones::Rooms::new(&facility).with_nested_room_tp_anchors(&facility, &mapgen),
    );
    assert_eq!(f.session.room_count(), facility.rooms.len());
    assert!(f.session.rooms_named(46).is_empty()); // no fabricated physical index
    assert!(f.handlers.game_console.get("roomtp").is_none());
    assert!(f.handlers.client.get("roomtp").is_none());

    let before_denial = f.session.role(2).unwrap().position;
    let denial = f.run(&Sender::Player(2), "roomtp SzGateB", 1.0).unwrap();
    assert!(
        denial.contains("Required permission: PlayersManagement"),
        "{denial}"
    );
    assert_eq!(f.session.role(2).unwrap().position, before_denial);

    let original = f.session.role(1).unwrap().position;
    for (index, (command, destination)) in [
        ("roomtp SzGateB", gate_destination),
        ("rtp sZgAtEb", gate_destination),
        ("ridtp 46", gate_destination),
        ("roomtp SzExterior", exterior_destination),
        ("ridtp Outside", exterior_destination),
    ]
    .into_iter()
    .enumerate()
    {
        let now = 2.0 + index as f64;
        assert!(f.session.teleport(1, original, &mut f.server, now));
        assert_ne!(original, destination);
        assert_eq!(
            f.run(&Sender::Player(1), command, now + 0.1).as_deref(),
            Some("You have been teleported."),
            "{command}"
        );
        assert_eq!(
            f.session.role(1).unwrap().position,
            destination,
            "{command}"
        );
    }
    println!("PB1_ROOMTP_GENERATED_GATE_B_AND_PERMISSION_OK");
}

#[test]
fn pb1_infiniteessence_toggles_only_for_ra_players_management_and_survives_rounds() {
    let mut f = fixture().expect("required PB1 Remote Admin fixtures");
    let def = f.handlers.remote_admin.get("infiniteessence").unwrap();
    assert!(def.aliases.is_empty());
    assert!(f.handlers.game_console.get("infiniteessence").is_none());
    assert!(f.handlers.client.get("infiniteessence").is_none());
    assert!(!f.session.scp953_admin_infinite_essence());
    let denial = f.run(&Sender::Player(2), "infiniteessence", 1.0).unwrap();
    assert!(
        denial.contains("Required permission: PlayersManagement"),
        "{denial}"
    );
    assert!(!f.session.scp953_admin_infinite_essence());

    let admin = Sender::Player(1);
    // Stock ignores extra arguments and toggles the same flag regardless.
    assert_eq!(
        f.run(&admin, "infiniteessence ignored", 1.0).as_deref(),
        Some("Infinite essence enabled."),
    );
    assert!(f.session.scp953_admin_infinite_essence());

    let mut next = fixture().expect("required second scene fixture");
    assert!(!next.session.scp953_admin_infinite_essence());
    next.session.carry_scp953_admin_timing(&f.session);
    assert!(next.session.scp953_admin_infinite_essence());
    assert_eq!(
        next.run(&admin, "infiniteessence", 1.0).as_deref(),
        Some("Infinite essence disabled."),
    );
    assert!(!next.session.scp953_admin_infinite_essence());
    assert!(f.session.scp953_admin_infinite_essence());
}

#[test]
fn pb1_decontamination_settime_assigns_elapsed_and_sends_only_to_ready_peers() {
    use sl_game::decontamination::{self, Status};

    let mut f = fixture().expect("required PB1 Remote Admin fixtures");
    let templates = sl_proto::Templates::load(
        &f.schema,
        &scp_fixtures::root().join("world/identities.json"),
    )
    .unwrap();
    let template = templates
        .scene
        .iter()
        .find(|t| t.behaviour_index(decontamination::COMPONENT).is_some())
        .expect("PB1 scene controller");
    let net_id = f.world.spawn(
        &mut f.server,
        sl_game::objects::instantiate(template),
        None,
        0.0,
    );
    assert!(f.session.set_decontamination(net_id, template));
    f.roles.get_mut(1).unwrap().permissions |= perm::ROUND_EVENTS;
    f.server.set_not_ready(2, 1.0);

    let elapsed_updates = |f: &mut Fixture, time: f64| {
        let id = mirror_proto::message_id(
            "LightContainmentZoneDecontamination.DecontaminationElapsedMessage",
        );
        let mut elapsed = Vec::new();
        f.server.flush(time);
        while let Some(tx) = f.server.poll_transmit() {
            for message in unbatch(&tx.data).unwrap().1 {
                let (message_id, payload) = unpack(message).unwrap();
                if message_id == id {
                    elapsed.push((tx.conn, NetworkReader::new(payload).read_f32().unwrap()));
                }
            }
        }
        elapsed
    };
    assert!(elapsed_updates(&mut f, 1.0).is_empty());

    let admin = Sender::Player(1);
    let denial = f
        .run(&Sender::Player(2), "decont settime 123", 1.1)
        .unwrap();
    assert!(
        denial.contains("Required permission: RoundEvents"),
        "{denial}"
    );
    for command in [
        "decont settime",
        "decont settime NaN",
        "decont settime Infinity",
        "decont settime 1 2",
    ] {
        assert_eq!(
            f.run(&admin, command, 1.2).as_deref(),
            Some("Invalid time.")
        );
    }
    assert!(
        f.session
            .set_decontamination_status(Status::Disabled, &mut f.world, &mut f.doors)
    );
    assert_eq!(
        f.run(&admin, "decont settime 1", 1.3).as_deref(),
        Some("Decontamination is currently disabled."),
    );
    assert!(elapsed_updates(&mut f, 1.3).is_empty());
    assert!(
        f.session
            .set_decontamination_status(Status::None, &mut f.world, &mut f.doors)
    );
    assert!(
        f.session
            .set_decontamination_time_offset(12.0, &mut f.world, 1.4)
    );

    assert_eq!(
        f.run(&admin, "decont settime 33.25", 1.5).as_deref(),
        Some("Set the elapsed time to: 33.25 seconds."),
    );
    assert_eq!(elapsed_updates(&mut f, 1.5), vec![(1, 33.25)]);
    assert_eq!(f.session.decontamination().unwrap().time_offset(), 12.0);
    assert_eq!(
        f.run(&admin, "decontamination settime -3.5", 1.6)
            .as_deref(),
        Some("Set the elapsed time to: -3.5 seconds."),
    );
    assert_eq!(elapsed_updates(&mut f, 1.6), vec![(1, -3.5)]);
}

#[test]
fn pb1_setgravity_uses_exact_components_after_quoted_player_targets() {
    let mut f = fixture().expect("required PB1 Remote Admin fixtures");
    f.session.set_nickname(1, "Quoted Player".to_owned());
    let sender = Sender::Player(1);
    let original_other = f.session.gravity(2);
    let response = f
        .run(&sender, r#"setgravity @"Quoted Player". 1 -7.5 2"#, 1.0)
        .unwrap();
    assert!(
        response.starts_with("Set gravity of 1 player to "),
        "{response}"
    );
    assert_eq!(f.session.gravity(1), [1.0, -7.5, 2.0]);
    assert_eq!(f.session.gravity(2), original_other);

    let id = f.players.get(1).unwrap().player_id;
    for command in [
        format!("setgravity {id} 0 -8 0 extra"),
        format!("setgravity {id} 0 NaN 0"),
        format!("setgravity {id} 0 -8 Infinity"),
    ] {
        let response = f.run(&sender, &command, 1.1).unwrap();
        assert!(
            response.starts_with("To execute this command")
                || response.starts_with("Unable to parse"),
            "{command}: {response}"
        );
        assert_eq!(f.session.gravity(1), [1.0, -7.5, 2.0]);
    }
    let response = f
        .run(&sender, &format!("setgravity {id} 0 -4.9 0"), 1.2)
        .unwrap();
    assert!(
        response.starts_with("Set gravity of 1 player to "),
        "{response}"
    );
    assert_eq!(f.session.gravity(1), [0.0, -4.9, 0.0]);
}

#[test]
fn pb1_longergrapple_keeps_ra_permission_and_owner_timing_across_rounds() {
    let mut f = fixture().expect("required PB1 Remote Admin fixtures");
    let def = f.handlers.remote_admin.get("longergrapple").unwrap();
    assert!(def.aliases.is_empty());
    assert!(f.handlers.game_console.get("longergrapple").is_none());
    assert!(f.handlers.client.get("longergrapple").is_none());

    let admin = Sender::Player(1);
    let denial = f.run(&Sender::Player(2), "longergrapple 20", 1.0).unwrap();
    assert!(
        denial.contains("Required permission: PlayersManagement"),
        "{denial}"
    );
    assert_eq!(f.session.scp953_grapple_extra_decision_time(), 0.0);

    let run = |fixture: &mut Fixture, command: &str, expected: &str, extra: f32| {
        assert_eq!(fixture.run(&admin, command, 1.0).as_deref(), Some(expected),);
        assert_eq!(fixture.session.scp953_grapple_extra_decision_time(), extra);
    };
    run(
        &mut f,
        "longergrapple",
        "Grapple decision time is now infinite.",
        999_999.0,
    );
    run(
        &mut f,
        "longergrapple",
        "Grapple decision time restored to defaults.",
        0.0,
    );
    run(
        &mut f,
        "longergrapple 2.25",
        "Default grapple decision time is now longer by 2.25 seconds.",
        2.25,
    );
    for invalid in ["NaN", "inf", "not-a-number"] {
        run(
            &mut f,
            &format!("longergrapple {invalid}"),
            "Unable to cast time argument.",
            2.25,
        );
    }

    f.session.reload_gameplay_config(SessionConfig {
        scp953_grapple_extra_decision_time: 12.0,
        ..SessionConfig::default()
    });
    assert_eq!(f.session.scp953_grapple_extra_decision_time(), 2.25);
    let mut next = fixture().expect("required second scene fixture");
    assert_eq!(next.session.scp953_grapple_extra_decision_time(), 0.0);
    next.session.carry_scp953_admin_timing(&f.session);
    assert_eq!(next.session.scp953_grapple_extra_decision_time(), 2.25);
    run(
        &mut next,
        "longergrapple -2.25",
        "Default grapple decision time is now shorter by 2.25 seconds.",
        -2.25,
    );
    run(
        &mut next,
        "longergrapple 0",
        "Grapple decision time restored to defaults.",
        0.0,
    );
    println!("PB1_LONGERGRAPPLE_RA_OWNER_LIFETIME_OK");
}

#[test]
fn buffer_reports_the_standard_output_console() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    assert_eq!(
        f.console("buffer"),
        vec!["Current ServerOutput is not TcpConsole!".to_owned()]
    );
    assert_eq!(
        f.console("bs"),
        vec!["Current ServerOutput is not TcpConsole!".to_owned()]
    );
}

#[test]
fn prr_validates_its_modes_and_prints_the_requested_log_lines() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    assert_eq!(
        f.console("prr"),
        vec!["Syntax error: prr <long/flood>".to_owned()]
    );
    assert_eq!(
        f.console("prr nope"),
        vec!["Syntax error: prr <long/flood>".to_owned()]
    );
    assert_eq!(
        f.console("prr flood 2"),
        vec![
            "Flood message #0.".to_owned(),
            "Flood message #1.".to_owned(),
            "Printed".to_owned(),
        ]
    );
    assert_eq!(
        f.console("prr flood"),
        vec!["Syntax error: prr flood <amount of messages>".to_owned()]
    );
    assert_eq!(
        f.console("prr long 9999"),
        vec!["Syntax error: too small length".to_owned()]
    );
    let printed = f.console("prr long 10000");
    assert_eq!(printed.len(), 2);
    assert_eq!(printed[0].len(), 10_000);
    assert!(printed[0].bytes().all(|b| b == b'a'));
    assert_eq!(printed[1], "Printed");
}

#[test]
fn wave_flags_follow_enum_try_parse_for_combinations_and_hex() {
    let syntax = |context: &str| {
        format!(
            "{context}. The correct syntax is \"wave set <wave> <flag> <value>\". Available flags:\n- Pause\n- Timer\n- Tokens\n- Trigger\n- None"
        )
    };
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf Timer,Pause 1", 1.0)
            .unwrap(),
        syntax("Specified flag has no specified action")
    );
    assert_eq!(
        f.run(&Sender::Console, "wave set ntf 0x8 2", 1.0).unwrap(),
        "Set NtfSpawnWave's Tokens to 2."
    );
}

// Second-pass QA: ten Tutorial paths. The trace is enabled only inside these tests; the
// server keeps it off by default. RA addresses the visible player id, not the connection id.
fn qa_force_tutorial(f: &mut Fixture, conn: ConnectionId, now: f64) {
    let player_id = f.players.get(conn).expect("player handle").player_id;
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {player_id} Tutorial"),
            now,
        )
        .expect("console reply");
    assert!(reply.contains("Tutorial"), "{reply}");
    assert_eq!(f.session.role(conn).unwrap().role, role::TUTORIAL);
}

fn qa_spawn_wave(f: &mut Fixture, wave: &str, now: f64) {
    let reply = f
        .run(&Sender::Console, &format!("wave spawn {wave} true"), now)
        .expect("console reply");
    assert!(reply.contains("force spawned"), "{reply}");
}

fn qa_trace_contains(f: &Fixture, needle: &str) -> bool {
    f.session
        .role_trace_lines("")
        .iter()
        .any(|line| line.contains(needle))
}

#[test]
fn tutorial_qa01_ra_force_on_spectator_survives_chaos_wave() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.set_role_trace(true);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    qa_force_tutorial(&mut f, 2, 1.0);
    qa_spawn_wave(&mut f, "chaos", 1.1);
    assert_eq!(f.session.role(2).unwrap().role, role::TUTORIAL);
    assert!(qa_trace_contains(
        &f,
        "source=remote_admin reason=forcerole"
    ));
    // The forced Tutorial is alive, so no wave assignment was recorded for it.
    // The trace is `old->new`; `Spectator->Tutorial` is the RA assignment. A living Tutorial
    // is never a wave candidate, so no wave event may target it.
    assert!(qa_trace_contains(
        &f,
        "Spectator->Tutorial source=remote_admin reason=forcerole"
    ));
    let lines = f.session.role_trace_lines("");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("note=ra_target_by_player_id")),
        "{lines:?}"
    );
    let target_id = format!(
        "/player:{}/conn:2",
        f.players.get(2).expect("player handle").player_id
    );
    assert!(
        f.session
            .role_trace_lines("wave")
            .iter()
            .all(|line| !line.contains(&target_id)),
        "a living Tutorial must not be assigned by a wave"
    );
}

#[test]
fn tutorial_qa02_ra_targets_player_id_not_connection_id() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    let player_id = f.players.get(2).unwrap().player_id;
    assert_ne!(
        player_id, 2,
        "the host occupies player id 1 in this fixture"
    );
    qa_force_tutorial(&mut f, 2, 1.0);
    assert_eq!(f.session.role(1).unwrap().role, role::FACILITY_GUARD);
    assert_eq!(f.session.role(2).unwrap().role, role::TUTORIAL);
}

#[test]
fn tutorial_qa03_force_on_class_d_survives_three_waves() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.set_role_trace(true);
    f.set_role(2, role::CLASS_D);
    qa_force_tutorial(&mut f, 2, 1.0);
    for (wave, now) in [("chaos", 1.1), ("ntf", 1.2), ("chaosmini", 1.3)] {
        qa_spawn_wave(&mut f, wave, now);
        assert_eq!(f.session.role(2).unwrap().role, role::TUTORIAL);
    }
    assert_eq!(f.session.role_trace_lines("wave").len(), 0);
}

#[test]
fn tutorial_qa04_force_on_scp_survives_waves() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.set_role(2, role::SCP_173);
    qa_force_tutorial(&mut f, 2, 1.0);
    qa_spawn_wave(&mut f, "chaos", 1.1);
    qa_spawn_wave(&mut f, "ntf", 1.2);
    assert_eq!(f.session.role(2).unwrap().role, role::TUTORIAL);
}

#[test]
fn tutorial_qa05_death_to_spectator_then_chaos_wave() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.set_role_trace(true);
    qa_force_tutorial(&mut f, 2, 1.0);
    let kill = sl_game::damage::DamageHandler::universal(
        sl_game::damage::KILL,
        sl_game::damage::translation::UNKNOWN,
    );
    assert!(
        f.session
            .kill(2, &kill, &f.players, &mut f.world, &mut f.server, 1.1)
    );
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    assert!(qa_trace_contains(
        &f,
        "Tutorial->Spectator source=damage reason=death"
    ));
    assert!(qa_trace_contains(&f, "respawn_queue=true"));
    qa_spawn_wave(&mut f, "chaos", 1.2);
    assert!(sl_game::roles::is_chaos(f.session.role(2).unwrap().role));
    assert!(qa_trace_contains(&f, "source=wave reason=chaos"));
    assert!(qa_trace_contains(&f, "Spectator->Chaos"));
}

#[test]
fn tutorial_qa06_wave_first_then_delayed_ra_assignment() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    qa_spawn_wave(&mut f, "chaos", 1.0);
    assert!(sl_game::roles::is_chaos(f.session.role(2).unwrap().role));
    qa_force_tutorial(&mut f, 2, 1.1);
    qa_spawn_wave(&mut f, "ntf", 1.2);
    assert_eq!(f.session.role(2).unwrap().role, role::TUTORIAL);
}

#[test]
fn tutorial_qa07_release_to_spectator_allows_the_next_wave() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    qa_force_tutorial(&mut f, 2, 1.0);
    let player_id = f.players.get(2).unwrap().player_id;
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {player_id} Spectator"),
            1.1,
        )
        .unwrap();
    assert!(reply.contains("Spectator"), "{reply}");
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    qa_spawn_wave(&mut f, "chaos", 1.2);
    assert!(sl_game::roles::is_chaos(f.session.role(2).unwrap().role));
}

#[test]
fn tutorial_qa08_overwatch_spectator_wave_path() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    qa_force_tutorial(&mut f, 2, 1.0);
    f.set_role(2, role::OVERWATCH);
    qa_spawn_wave(&mut f, "chaos", 1.1);
    assert_eq!(f.session.role(2).unwrap().role, role::OVERWATCH);
    f.set_role(2, role::SPECTATOR);
    qa_spawn_wave(&mut f, "chaos", 1.2);
    assert!(sl_game::roles::is_chaos(f.session.role(2).unwrap().role));
}

#[test]
fn tutorial_qa09_trace_records_wave_source_and_queue_state() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.set_role_trace(true);
    // Keep the Tutorial alive and let the other player be collected by a wave.
    qa_force_tutorial(&mut f, 2, 1.0);
    f.set_role(1, role::SPECTATOR);
    qa_spawn_wave(&mut f, "chaos", 1.1);
    let lines = f.session.role_trace_lines("");
    let wave_line = lines
        .iter()
        .find(|line| line.contains("source=wave reason=chaos"))
        .expect("a wave assignment was traced");
    assert!(wave_line.contains("respawn_queue=true"), "{wave_line}");
    assert!(wave_line.contains("wave=chaos"), "{wave_line}");
    assert!(wave_line.contains("phase="), "{wave_line}");
    assert!(!wave_line.contains("steam"), "{wave_line}");
}

#[test]
fn tutorial_qa10_two_consecutive_waves_never_take_the_tutorial() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    f.session.set_role_trace(true);
    f.set_role(1, role::SPECTATOR);
    qa_force_tutorial(&mut f, 2, 1.0);
    qa_spawn_wave(&mut f, "chaos", 1.1);
    // Put the same spectator back into the pool so the second wave also assigns a role.
    f.set_role(1, role::SPECTATOR);
    qa_spawn_wave(&mut f, "ntf", 1.2);
    assert_eq!(f.session.role(2).unwrap().role, role::TUTORIAL);
    let target_id = format!(
        "/player:{}/conn:2",
        f.players.get(2).expect("player handle").player_id
    );
    let wave_events = f.session.role_trace_lines("wave");
    assert_eq!(wave_events.len(), 2, "{wave_events:?}");
    assert!(
        wave_events.iter().all(|line| !line.contains(&target_id)),
        "{wave_events:?}"
    );
}

#[test]
fn tutorial_qa11_trace_candidates_reports_living_tutorial_as_rejected() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    qa_force_tutorial(&mut f, 2, 1.0);
    // `role_trace` is a game-console command, not an RA one.
    let logs = f.console("role_trace candidates");
    let text = logs.join("\n");
    assert!(text.contains("Tutorial"), "{text}");
    assert!(text.contains("rejected (living role)"), "{text}");
    assert!(!text.contains("candidate)"), "{text}");
}

// Second-pass QA: the exact `$9` wire payload and the client-side order of RA dummy buttons.
// `RaDummyActions.ClientReceive` splits on commas; `DummyData.Receive` starts a group on `___`
// and adds later words to it; `GetData` deduplicates groups and actions by first occurrence;
// `DummyMenu.UpdateButtons` copies those lists verbatim into the visible buttons.
#[derive(Debug, PartialEq, Eq)]
struct ClientGroup {
    name: String,
    actions: Vec<String>,
}

fn client_receive_dummy_actions(payload: &str) -> Vec<(u32, Vec<ClientGroup>)> {
    // `RaDummyActions.ReceiveData` cuts everything before the first `***`.
    let at = payload
        .find("***")
        .expect("the payload contains a dummy id");
    let words: Vec<&str> = payload[at..].split(',').collect();
    let mut dummies: Vec<(u32, Vec<ClientGroup>)> = Vec::new();
    for word in &words {
        if word.is_empty() {
            continue;
        }
        if let Some(net_id) = word.strip_prefix("***") {
            dummies.push((net_id.parse::<u32>().unwrap(), Vec::new()));
            continue;
        }
        let groups = &mut dummies.last_mut().expect("dummy id precedes words").1;
        if let Some(name) = word.strip_prefix("___") {
            groups.push(ClientGroup {
                name: name.to_owned(),
                actions: Vec::new(),
            });
        } else {
            let group = if groups.is_empty() {
                groups.push(ClientGroup {
                    name: "Miscellaneous".to_owned(),
                    actions: Vec::new(),
                });
                &mut groups[0]
            } else {
                groups.last_mut().unwrap()
            };
            group.actions.push((*word).to_owned());
        }
    }
    dummies
}

fn client_dummy_buttons(dummies: &[(u32, Vec<ClientGroup>)]) -> (Vec<String>, Vec<String>) {
    let mut groups = Vec::new();
    let mut actions = Vec::new();
    for (_, data) in dummies {
        for group in data {
            if !groups.contains(&group.name) {
                groups.push(group.name.clone());
            }
            if group.name == groups.first().map(String::as_str).unwrap_or_default() {
                for action in &group.actions {
                    if !actions.contains(action) {
                        actions.push(action.clone());
                    }
                }
            }
        }
    }
    (groups, actions)
}

#[test]
fn dummy_panel_wire_format_and_client_button_order() {
    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn WireBot", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    let net_id = f.players.get(dummy).unwrap().net_id;
    f.set_role(dummy, role::CLASS_D);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    let expected = format!(
        "$9 $9 ***{net_id},___MouseLook,CurrentHorizontal-1,CurrentHorizontal+1,CurrentVertical-1,CurrentVertical+1,CurrentHorizontal-10,CurrentHorizontal+10,CurrentVertical-10,CurrentVertical+10,CurrentHorizontal-45,CurrentHorizontal+45,CurrentVertical-45,CurrentVertical+45,CurrentHorizontal-180,CurrentHorizontal+180,CurrentVertical-180,CurrentVertical+180,___Motor,Walk left 0.05m,Walk right 0.05m,Walk forward 0.05m,Walk back 0.05m,Walk left 0.2m,Walk right 0.2m,Walk forward 0.2m,Walk back 0.2m,Walk left 0.5m,Walk right 0.5m,Walk forward 0.5m,Walk back 0.5m,Walk left 1.5m,Walk right 1.5m,Walk forward 1.5m,Walk back 1.5m,___FpcJumpController,Jump,"
    );
    assert_eq!(panel, expected);

    // `RemoteAdminResponse.Serialize`: flags, big-endian u32 length, then UTF-8 text.
    let wire = sl_game::admin::text::serialize_response(&panel, true, false, "");
    assert_eq!(wire[0], 1);
    let len = u32::from_be_bytes([wire[1], wire[2], wire[3], wire[4]]) as usize;
    assert_eq!(len, panel.len());
    assert_eq!(&wire[5..5 + len], panel.as_bytes());

    let parsed = client_receive_dummy_actions(&panel);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].0, net_id);
    let (groups, actions) = client_dummy_buttons(&parsed);
    // The client never sorts: button order is the wire order.
    assert_eq!(
        groups,
        ["MouseLook", "Motor", "FpcJumpController"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        actions.first().map(String::as_str),
        Some("CurrentHorizontal-1")
    );
    assert_eq!(
        actions.last().map(String::as_str),
        Some("CurrentVertical+180")
    );
}

#[test]
fn dummy_item_group_order_follows_dictionary_slot_reuse_after_drop_and_give() {
    use sl_game::inventory::item;

    let Some(mut f) = fixture() else {
        strict_fixture_missing!();
        return;
    };
    if !install_inventory_data(&mut f) {
        return;
    }
    f.run(&Sender::Console, "dummy spawn SlotBot", 1.0).unwrap();
    let dummy = f.players.dummies()[0];
    let player_id = f.players.get(dummy).unwrap().player_id;
    f.set_role(dummy, role::SCIENTIST);
    for kind in [item::COIN, item::MEDKIT] {
        assert!(
            !f.run(&Sender::Console, &format!("give {player_id} {kind}"), 1.0)
                .unwrap()
                .contains("Failed")
        );
    }
    f.session.update_dummy_keys(&f.players, 1.01);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    let items_before = f.session.inventory_items(dummy);
    let coin_serial = items_before
        .iter()
        .find(|(_, kind)| *kind == item::COIN)
        .expect("the coin was given")
        .0;
    let first_medkit_serial = items_before
        .iter()
        .find(|(_, kind)| *kind == item::MEDKIT)
        .expect("the medkit was given")
        .0;
    let last_medkit_serial = items_before
        .iter()
        .rev()
        .find(|(_, kind)| *kind == item::MEDKIT)
        .expect("the medkit was given")
        .0;
    let coin_name = f
        .schema
        .enum_name("ItemType", i64::from(item::COIN))
        .unwrap()
        .to_owned();
    let medkit_name = f
        .schema
        .enum_name("ItemType", i64::from(item::MEDKIT))
        .unwrap()
        .to_owned();
    let group_of = |name: &str, serial: u16| format!("___{name} (#{serial}),");
    let first_coin = panel.find(&group_of(&coin_name, coin_serial)).unwrap();
    let first_medkit = panel
        .find(&group_of(&medkit_name, first_medkit_serial))
        .unwrap();
    assert!(first_medkit < first_coin);

    // `ServerRemoveItem` frees the coin's dictionary slot. The next `give` reuses that slot,
    // so the new medkit group moves ahead of the original medkit instead of being appended.
    assert!(
        f.run(
            &Sender::Console,
            &format!("removeitem {player_id} {}", item::COIN),
            1.1,
        )
        .unwrap()
        .contains("affected 1 player")
    );
    assert!(
        f.session
            .inventory_items(dummy)
            .iter()
            .all(|(_, kind)| *kind != item::COIN)
    );
    assert!(
        !f.run(
            &Sender::Console,
            &format!("give {player_id} {}", item::MEDKIT),
            1.2,
        )
        .unwrap()
        .contains("Failed")
    );
    f.session.update_dummy_keys(&f.players, 1.21);
    let panel = f
        .panel_request(admin::comms::id::DUMMY_ACTIONS, "")
        .unwrap();
    let new_medkit = f
        .session
        .inventory_items(dummy)
        .iter()
        .find(|(serial, kind)| {
            *kind == item::MEDKIT && *serial != first_medkit_serial && *serial != last_medkit_serial
        })
        .expect("a second medkit was given")
        .0;
    let new_position = panel.find(&group_of(&medkit_name, new_medkit)).unwrap();
    let last_position = panel
        .find(&group_of(&medkit_name, last_medkit_serial))
        .unwrap();
    assert!(
        new_position < last_position,
        "the new medkit reuses the coin's slot: {panel}"
    );
}

#[test]
#[ignore = "requires stock PB2 gameplay fixtures"]
fn pb2_late_spectator_receives_seven_default_round_dummies() {
    pb2_late_spectator_default_round_dummies(7);
}

#[test]
#[ignore = "requires stock PB2 gameplay fixtures"]
fn pb2_late_spectator_receives_six_default_round_dummies() {
    pb2_late_spectator_default_round_dummies(6);
}

fn pb2_late_spectator_default_round_dummies(dummy_count: usize) {
    use mirror_proto::{NetworkWriter, message_id};
    use sl_game::roles::{ROLE_SYNC_INFO, ROLE_SYNC_INFO_PACK, is_fpc, is_spectatable};
    use sl_game::waypoints::RelativePosition;
    let mut f = fixture().expect("required PB2 fixtures");
    // Match the local RA report: one real player and six or seven ordinary default
    // dummies added before the forced round starts. No artificial role changes
    // on the dummies, and no spectator-hidden flags.
    let other = f.players.get(2).unwrap();
    f.session.on_disconnected(2, Some(other.net_id));
    f.players
        .on_disconnected(&mut f.world, &mut f.server, 2, 0.6);
    f.server.on_disconnected(2);
    f.join_order.retain(|&conn| conn != 2);
    f.set_role(1, role::NONE);
    f.session.config.online_mode = false;
    f.session.config.late_join_time = 0.0;

    let data = scp_fixtures::root();
    let facility = MapGenerator::new(&MapGenData::load(&data.join("world/mapgen.json")).unwrap())
        .unwrap()
        .generate(12345);
    f.session.waypoints = Waypoints::from_net_ids(
        facility
            .rooms
            .iter()
            .enumerate()
            .map(|(i, r)| (100 + i as u32, r.position))
            .collect(),
    );
    let templates =
        sl_proto::Templates::load(&f.schema, &data.join("world/identities.json")).unwrap();
    let summary = templates
        .scene
        .iter()
        .find(|t| t.behaviour_index(sl_game::round_end::COMPONENT).is_some())
        .expect("PB2 RoundSummary")
        .clone();
    let summary_id = f.world.spawn(
        &mut f.server,
        sl_game::objects::instantiate(&summary),
        None,
        0.7,
    );
    f.session.set_round_summary(summary_id, summary, 0.7);
    assert!(f.session.set_round_locked(true));

    let disguises: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.join("world/disguises.json")).unwrap()).unwrap();
    let p = sl_game::scp953::Scp953Params::from_roles(
        &f.roles_data,
        serde_json::from_value(disguises["disguises"].clone()).unwrap(),
    )
    .unwrap();
    f.session.set_scp953(p);

    for n in 0..dummy_count {
        assert_eq!(
            f.run(&Sender::Console, "dummy spawn", 1.0 + n as f64 * 0.1)
                .unwrap(),
            "A dummy has been spawned."
        );
    }
    let dummies = f.players.dummies().to_vec();
    assert_eq!(dummies.len(), dummy_count);
    let mut ready = vec![(1, "local_player".to_owned())];
    ready.extend(
        dummies
            .iter()
            .map(|&c| (c, sl_game::auth::DUMMY_USER_ID.to_owned())),
    );
    f.players.update(&mut f.world, 1.8).unwrap();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 1.8);
    assert!(f.session.force_start(&mut f.world, 1.8));
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 3.0);
    assert!(f.session.round_started());
    let expected: HashMap<u32, (ConnectionId, i8, i32)> = dummies
        .iter()
        .map(|&conn| {
            let handle = f.players.get(conn).unwrap();
            let state = f.session.role(conn).unwrap();
            assert!(
                is_spectatable(state.role),
                "default dummy {conn} received non-spectatable role {}",
                state.role
            );
            (handle.net_id, (conn, state.role, handle.player_id))
        })
        .collect();
    assert_eq!(expected.len(), dummy_count);

    let original = f.players.get(1).unwrap();
    f.session.on_disconnected(1, Some(original.net_id));
    f.players
        .on_disconnected(&mut f.world, &mut f.server, 1, 4.0);
    f.server.on_disconnected(1);
    ready.retain(|(c, _)| *c != 1);
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 4.0);
    f.server.flush(4.0);
    while f.server.poll_transmit().is_some() {}

    let host = f.players.host().unwrap();
    assert_eq!(
        f.players.factory.get(
            f.world.get(host.net_id).unwrap(),
            "CharacterClassManager",
            "RoundStarted"
        ),
        Some(&[1][..])
    );

    f.server.on_connected(1, 5.0);
    let late = f
        .players
        .on_add_player(&mut f.world, &mut f.server, 1, 5.0)
        .unwrap()
        .unwrap();
    assert_ne!(late.net_id, original.net_id);
    f.session.on_player_added(1);
    ready.push((1, "local_player".to_owned()));
    f.session
        .on_ready_client(1, &f.players, &mut f.world, &mut f.server, 5.0);
    // A gameplay update before a due Mirror send tick cannot advance the
    // pending transition. Then follow the production owner send/update order.
    f.players.update(&mut f.world, 5.001).unwrap();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 5.001);
    assert_eq!(f.session.role(1).unwrap().role, role::NONE);
    f.server.flush(5.002);
    f.players.update(&mut f.world, 5.01).unwrap();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 5.01);
    f.server.flush(5.01);

    let mut spawned = std::collections::HashSet::new();
    let mut roles = HashMap::new();
    let mut fpc_positions = std::collections::HashSet::new();
    let mut self_spectator = 0;
    let mut round_notice_count = 0;
    let mut host_round_started_on_wire = false;
    let mut initial_spawn_finished = false;
    let mut snapshot_batch = None;
    let mut local_role_batch = None;
    let mut batch = 0;
    while let Some(tx) = f.server.poll_transmit() {
        if tx.conn != 1 {
            continue;
        }
        batch += 1;
        for packet in unbatch(&tx.data).unwrap().1 {
            if let Some(Message::Rpc(call)) = Message::decode(packet).unwrap()
                && call.function_hash
                    == mirror_proto::function_hash(
                        "System.Void CharacterClassManager::RpcRoundStarted()",
                    )
            {
                assert_eq!(call.net_id, host.net_id);
                assert_eq!(
                    call.component_index,
                    f.players
                        .factory
                        .component_index("CharacterClassManager")
                        .unwrap()
                );
                assert!(call.payload.is_empty());
                assert_eq!(
                    self_spectator, 1,
                    "round-state notice follows the local Spectator role"
                );
                round_notice_count += 1;
            }
            if matches!(
                Message::decode(packet).unwrap(),
                Some(Message::ObjectSpawnFinished)
            ) {
                initial_spawn_finished = true;
            }
            if let Some(Message::Spawn(spawn)) = Message::decode(packet).unwrap() {
                spawned.insert(spawn.net_id);
                if spawn.net_id == host.net_id {
                    // CharacterClassManager.SerializeSyncVars(initialState=true):
                    // pastebin string, max players ushort, RoundStarted bool.
                    // Decode the actual observer payload, not the server's field.
                    let index = usize::from(
                        f.players
                            .factory
                            .component_index("CharacterClassManager")
                            .unwrap(),
                    );
                    let mut payload = NetworkReader::new(spawn.payload.as_deref().unwrap());
                    let mask = payload.read_var_u64().unwrap();
                    assert_ne!(mask & (1u64 << index), 0);
                    for (i, component) in f
                        .world
                        .get(host.net_id)
                        .unwrap()
                        .components
                        .iter()
                        .enumerate()
                        .take(index)
                    {
                        if mask & (1u64 << i) == 0 {
                            continue;
                        }
                        // Mirror's safety byte is modulo 256, not a length prefix.
                        // Component size is used only to locate the game field.
                        let mut frame = NetworkWriter::new();
                        mirror_proto::component::serialize_component(
                            &**component,
                            &mut frame,
                            true,
                        );
                        let size = frame.as_bytes().len();
                        assert_eq!(payload.read_u8().unwrap(), (size - 1) as u8);
                        payload.read_bytes(size - 1).unwrap();
                    }
                    let len = usize::from(payload.read_u8().unwrap());
                    let mut class = NetworkReader::new(payload.read_bytes(len).unwrap());
                    class.read_string().unwrap();
                    class.read_u16().unwrap();
                    host_round_started_on_wire = class.read_bool().unwrap();
                    assert!(host_round_started_on_wire);
                    assert_eq!(class.remaining(), 0);
                }
                if expected.contains_key(&spawn.net_id) {
                    assert!(!spawn.is_owner && !spawn.is_local_player);
                }
            }
            let (id, body) = unpack(packet).unwrap();
            let mut reader = NetworkReader::new(body);
            if id == message_id(ROLE_SYNC_INFO_PACK) {
                snapshot_batch = Some(batch);
                assert!(initial_spawn_finished && host_round_started_on_wire);
                assert!(roles.is_empty(), "single initial rolepack");
                assert!(
                    spawned.contains(&host.net_id)
                        && spawned.contains(&summary_id)
                        && spawned.contains(&late.net_id)
                );
                for _ in 0..reader.read_u16().unwrap() {
                    let net_id = reader.read_u32().unwrap();
                    let role = reader.read_i8().unwrap();
                    assert!(roles.insert(net_id, role).is_none());
                    if net_id == late.net_id {
                        assert_eq!(role, role::NONE);
                        reader.read_u8().unwrap();
                    }
                    if is_fpc(role) {
                        if sl_game::roles::uses_unit_names(role) {
                            reader.read_u8().unwrap();
                        }
                        if role == role::SCP_049_2 {
                            reader.read_u16().unwrap();
                            reader.read_bool().unwrap();
                        }
                        let position = RelativePosition::read(&mut reader).unwrap();
                        reader.read_u16().unwrap();
                        if expected.contains_key(&net_id) {
                            assert_ne!(
                                position.waypoint, 0,
                                "valid initial camera anchor for role {role}"
                            );
                        }
                    }
                }
                assert_eq!(reader.remaining(), 0, "entire native rolepack parsed");
            } else if id == message_id(ROLE_SYNC_INFO) {
                let owner = reader.read_u32().unwrap();
                let role = reader.read_i8().unwrap();
                if owner == late.net_id && role == role::SPECTATOR {
                    local_role_batch = Some(batch);
                    assert!(initial_spawn_finished && host_round_started_on_wire);
                    assert_eq!(reader.read_u8().unwrap(), sl_game::roles::spawn_flags::ALL);
                    assert_eq!(reader.read_u8().unwrap(), 0, "SpectatorSpawnReason.None");
                    assert_eq!(reader.remaining(), 0);
                    self_spectator += 1;
                    assert!(expected.keys().all(|id| roles.contains_key(id)));
                }
            } else if id == message_id(sl_game::fpc::FPC_POSITION) {
                for _ in 0..reader.read_u16().unwrap() {
                    let player_id = sl_game::fpc::read_player_id(&mut reader).unwrap();
                    let sync = sl_game::fpc::SyncData::read(&mut reader).unwrap();
                    if sync.position.is_some() {
                        fpc_positions.insert(player_id);
                    }
                }
            } else if id == message_id(sl_game::session::spectating::SPECTATABLE_VISIBILITY_MESSAGE)
            {
                let player_id = sl_game::fpc::read_player_id(&mut reader).unwrap();
                let hidden = reader.read_bool().unwrap();
                assert!(
                    !hidden || !expected.values().any(|(_, _, id)| *id == player_id),
                    "ordinary dummy must not be hidden"
                );
            }
        }
    }
    assert_eq!(self_spectator, 1);
    assert_eq!(
        round_notice_count, 1,
        "new late Spectator receives exactly one local round-state notice"
    );
    assert_eq!(f.session.role(1).unwrap().role, role::SPECTATOR);
    assert!(host_round_started_on_wire);
    assert!(snapshot_batch.is_some() && local_role_batch.is_some());
    assert!(
        snapshot_batch < local_role_batch,
        "the initial roster must leave in the earlier owner send stage; a same-batch late Spectator can precede RoundSummary.Start"
    );
    eprintln!(
        "PB2 late spectator: roster batch {snapshot_batch:?}; local role batch {local_role_batch:?}"
    );
    assert_eq!(roles.len(), dummy_count + 2);
    for (&net_id, &(conn, role, player_id)) in &expected {
        assert!(spawned.contains(&net_id));
        assert_eq!(roles.get(&net_id), Some(&role));
        if is_fpc(role) {
            assert!(
                fpc_positions.contains(&player_id),
                "dummy role {role} has an initial FPC update"
            );
        }
        let mut writer = NetworkWriter::new();
        writer.write_u32(net_id);
        assert!(f.session.on_spectated_net_id(
            1,
            writer.as_bytes(),
            &f.players,
            &mut f.server,
            5.1
        ));
        assert_eq!(
            f.session
                .ready_effective_player_view_position(1, &f.players, &f.world, &f.server),
            Some(f.session.role(conn).unwrap().position),
            "target can be selected without a respawn"
        );
    }
}

/// `SetHealthCommand` sets `HealthStat.CurValue`, which the maximum does not limit; healing it does.
#[test]
fn health_can_be_set_past_the_maximum() {
    let Some(mut f) = fixture() else { return };
    let id = f.players.get(1).unwrap().player_id;
    let max = f.session.health(1).unwrap().max_health;
    f.console(&format!("/hp {id} 1111"));
    let health = f.session.health(1).unwrap();
    assert_eq!((health.health, health.max_health), (1111.0, max));
    f.console(&format!("/heal {id} 5"));
    assert_eq!(f.session.health(1).unwrap().health, max);
    f.console(&format!("/hp {id} 1111"));
    f.console(&format!("/hp {id} 0"));
    assert_eq!(f.session.health(1).unwrap().health, max);
}

#[test]
fn pb2_doortp_checkpoint_a_and_b_reach_distinct_generated_doors() {
    const A: &str = "CHECKPOINT_EZ_HCZ_A";
    const B: &str = "CHECKPOINT_EZ_HCZ_B";
    let root = scp_fixtures::root();
    let mapgen_file = root.join("world/mapgen.json");
    if !mapgen_file.exists() {
        strict_fixture_missing!();
        return;
    }
    let data = MapGenData::load(mapgen_file).unwrap();
    let generator = MapGenerator::new(&data).unwrap();
    // 424242 and 20261230 had two raw B tags; 12345 already assigned A/B correctly.
    for seed in [424242, 20261230, 12345] {
        let Some(mut f) = fixture() else {
            strict_fixture_missing!();
            return;
        };
        let templates =
            sl_proto::Templates::load(&f.schema, &root.join("world/identities.json")).unwrap();
        let facility = generator.generate(seed);
        let (map, missing) = sl_game::map::pb2_map_objects(&facility, &templates);
        assert!(missing.is_empty(), "seed={seed}: {missing:?}");
        let mut owners = HashMap::new();
        let mut anchors = Vec::new();
        for object in map {
            let id = f.world.spawn(&mut f.server, object.object, None, 1.0);
            owners.insert((object.instance, object.path), id);
            if object.template.net_id_waypoint {
                anchors.push((id, object.world_position));
            }
            f.doors.add(
                id,
                &object.template,
                object.world_position,
                object.world_rotation,
            );
            f.doors.set_room(id, object.instance);
        }
        f.session.waypoints = Waypoints::from_net_ids(anchors);
        f.doors
            .set_names(sl_game::distribution::door_names(&data, &facility, &owners));
        let doors = f.doors.ra_doors(&f.world);
        let named = [A, B].map(|name| {
            let mut matching = doors
                .iter()
                .filter(|door| door.main && door.name.as_deref() == Some(name));
            let door = matching
                .next()
                .unwrap_or_else(|| panic!("seed={seed} missing {name}"));
            assert!(matching.next().is_none(), "seed={seed} duplicate {name}");
            door
        });
        assert_ne!(named[0].net_id, named[1].net_id);
        assert!((named[0].position[2] - named[1].position[2]).abs() > 30.0);
        // Execute the exact RemoteAdmin command produced by RaDoorButton.Value,
        // and ensure the authoritative and encoded positions both follow the selected door.
        let player_id = f.players.get(1).unwrap().player_id;
        for (index, (name, door)) in [A, B, A]
            .into_iter()
            .zip([named[0], named[1], named[0]])
            .enumerate()
        {
            let response = f
                .run(
                    &Sender::Player(1),
                    &format!("doortp {player_id} {name}."),
                    2.0 + index as f64,
                )
                .unwrap();
            assert!(
                response.contains("affected 1 player"),
                "seed={seed}, {name}: {response}"
            );
            let [x, y, z] = door.position;
            let expected = [x, y + 1.0, z];
            assert_eq!(f.session.role(1).unwrap().position, expected);
            let wire = f.session.fpc_state(1).unwrap().position;
            assert!(!wire.out_of_range);
            let decoded = f.session.waypoints.world(&wire);
            assert!(
                (0..3).all(|axis| (decoded[axis] - expected[axis]).abs() < 0.01),
                "seed={seed} {name}: {decoded:?} != {expected:?}"
            );
        }
    }
}
