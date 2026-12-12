//! `GiveLoadoutCommand` and the spawn flags of `ForceRoleCommand` through the Remote Admin
//! dispatcher: the role's starting inventory replaces (or extends) the target's items, only
//! the ten defined roles work, the round must be started, and GivingItems is required.
//! `forcerole` must apply `AssignInventory` and `UseSpawnpoint` independently. Needs the
//! extracted data.

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, unbatch, unpack};
use sl_admin::permissions::perm;
use sl_game::admin::{self, Ctx, HandlerKind, Handlers, Requests, Sender, ServerInfo, ServerRoles};
use sl_game::auth::{AuthSettings, Authentication};
use sl_game::doors::Doors;
use sl_game::firearms::AddReason;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

// `RoleSpawnFlags` values from the extracted schema.
const SPAWN_NONE: u8 = 0;
const SPAWN_ASSIGN_INVENTORY: u8 = 1;
const SPAWN_USE_SPAWNPOINT: u8 = 2;
/// 15.0 `RoleSpawnFlags.ShowIntroScreen`: gates only the client's intro screen.
const SPAWN_SHOW_INTRO_SCREEN: u8 = 4;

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

fn fixture(start_round: bool) -> Option<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let names = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/items.json",
    ];
    let paths: Vec<_> = names.iter().map(|n| root.join(n)).collect();
    if paths.iter().any(|p| !p.exists()) {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing loadout fixtures"
        );
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles_data: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let items = ItemData::parse(&std::fs::read_to_string(&paths[4]).unwrap()).unwrap();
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
    session.set_inventories(Inventories::new(items));
    let mut roles = ServerRoles::default();
    let mut join_order = Vec::new();
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        server.set_ready(conn);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap();
        session.on_player_added(conn);
        roles.on_player_added(conn);
        join_order.push(conn);
    }
    let p1 = roles.get_mut(1).unwrap();
    p1.permissions = perm::GIVING_ITEMS;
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
    let ready = f.ready();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 0.0);
    if start_round {
        f.session.force_start(&mut f.world, 0.0);
        f.session
            .update(&f.players, &mut f.world, &mut f.server, &ready, 1.0);
    }
    Some(f)
}

impl Fixture {
    fn ready(&self) -> Vec<(ConnectionId, String)> {
        self.join_order
            .iter()
            .map(|&c| (c, format!("ID_Offline_{c}")))
            .collect()
    }

    fn run(&mut self, sender: &Sender, query: &str, now: f64) -> Option<String> {
        self.with_ctx(
            now,
            |ctx, sender| admin::execute_command(ctx, sender, query),
            sender,
        )
    }

    /// The exact path of an encrypted Remote Admin channel message: `process_query` checks the
    /// sender's RA status before dispatching. The UI is a player, never `Sender::Console`.
    fn run_ra(&mut self, sender: &Sender, query: &str, now: f64) {
        self.with_ctx(
            now,
            |ctx, sender| admin::process_query(ctx, sender, query),
            sender,
        );
    }

    fn with_ctx<R>(
        &mut self,
        now: f64,
        f: impl FnOnce(&mut Ctx<'_>, &Sender) -> R,
        sender: &Sender,
    ) -> R {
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
        let sender = sender.clone();
        f(&mut ctx, &sender)
    }

    /// `ServerConsole.EnterCommand` for GameConsole-only commands such as `1509`.
    fn console(&mut self, line: &str, now: f64) -> Vec<String> {
        self.requests.logs.clear();
        self.with_ctx(
            now,
            |ctx, _| {
                admin::console_command_as(ctx, line, &Sender::Console);
            },
            &Sender::Console,
        );
        self.requests
            .logs
            .iter()
            .map(|(text, _)| text.clone())
            .collect()
    }

    fn pid(&self, conn: ConnectionId) -> i32 {
        self.players.get(conn).unwrap().player_id
    }

    fn items(&self, conn: ConnectionId) -> Vec<i32> {
        self.session
            .inventories()
            .unwrap()
            .items(conn)
            .iter()
            .map(|(_, t)| *t)
            .collect()
    }

    /// Drain the RoleSyncInfo messages queued by a role assignment and return their receivers.
    fn role_sync_receivers(&mut self, net_id: u32, r: i8, now: f64) -> Vec<ConnectionId> {
        self.server.flush(now);
        let sync_id = mirror_proto::message_id("PlayerRoles.RoleSyncInfo");
        let mut receivers = Vec::new();
        while let Some(tx) = self.server.poll_transmit() {
            for message in unbatch(&tx.data).unwrap().1 {
                let (id, payload) = unpack(message).unwrap();
                if id != sync_id {
                    continue;
                }
                let mut reader = NetworkReader::new(payload);
                if reader.read_u32().ok() == Some(net_id) && reader.read_i8().ok() == Some(r) {
                    receivers.push(tx.conn);
                }
            }
        }
        receivers.sort_unstable();
        receivers.dedup();
        receivers
    }
}

#[test]
fn ra_spawn_flags_preserve_inventory_policy_while_effects_reset_and_protection_is_granted() {
    let Some(mut f) = fixture(true) else { return };
    f.roles.get_mut(1).unwrap().permissions |= perm::FORCECLASS_WITHOUT_RESTRICTIONS;
    f.session.config.spawn_protect = sl_game::spawn_protect::SpawnProtection {
        enabled: true,
        can_shoot: false,
        prevent_all: false,
        duration: 8.0,
        teams: vec![i32::from(sl_game::roles::team::CLASS_D)],
    };
    let target = f.pid(2);
    for flags in [
        SPAWN_NONE,
        SPAWN_ASSIGN_INVENTORY,
        SPAWN_USE_SPAWNPOINT,
        SPAWN_ASSIGN_INVENTORY | SPAWN_USE_SPAWNPOINT,
    ] {
        f.session.set_role(
            2,
            role::FACILITY_GUARD,
            &f.players,
            &mut f.world,
            &mut f.server,
            2.0,
            &mut rand::thread_rng(),
        );
        let before = f.items(2);
        assert!(
            f.session
                .enable_effect(2, "Poisoned", 30.0, &f.players, &mut f.world)
        );
        assert_ne!(f.session.effect_intensity(2, "Poisoned"), 0);
        f.run_ra(
            &Sender::Player(1),
            &format!("forcerole {target}. ClassD {flags}"),
            3.0 + f64::from(flags),
        );
        assert_eq!(f.session.role(2).unwrap().role, role::CLASS_D);
        assert_eq!(f.session.effect_intensity(2, "Poisoned"), 0);
        assert_ne!(f.session.effect_intensity(2, "SpawnProtected"), 0);
        if flags & SPAWN_ASSIGN_INVENTORY == 0 {
            assert_eq!(f.items(2), before, "flags {flags} must preserve inventory");
        } else {
            assert!(f.items(2).is_empty(), "ClassD loadout is empty");
        }
    }
}

#[test]
fn ra_scp_role_death_and_disconnect_clear_effects_for_the_next_life() {
    let Some(mut f) = fixture(true) else { return };
    f.roles.get_mut(1).unwrap().permissions |= perm::FORCECLASS_WITHOUT_RESTRICTIONS;
    f.session.set_role(
        2,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut rand::thread_rng(),
    );
    assert!(
        f.session
            .enable_effect(2, "Poisoned", 30.0, &f.players, &mut f.world)
    );
    let target = f.pid(2);
    let flags = SPAWN_ASSIGN_INVENTORY | SPAWN_USE_SPAWNPOINT;
    f.run_ra(
        &Sender::Player(1),
        &format!("forcerole {target}. Scp173 {flags}"),
        3.0,
    );
    assert_eq!(f.session.role(2).unwrap().role, role::SCP_173);
    assert_eq!(f.session.effect_intensity(2, "Poisoned"), 0);
    assert!(
        f.session
            .enable_effect(2, "Poisoned", 30.0, &f.players, &mut f.world)
    );
    let death =
        sl_game::damage::DamageHandler::universal(5000.0, sl_game::damage::translation::UNKNOWN);
    assert!(
        f.session
            .kill(2, &death, &f.players, &mut f.world, &mut f.server, 4.0)
    );
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    assert_eq!(f.session.effect_intensity(2, "Poisoned"), 0);
    f.session.set_role(
        2,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        5.0,
        &mut rand::thread_rng(),
    );
    assert!(
        f.session
            .enable_effect(2, "Poisoned", 30.0, &f.players, &mut f.world)
    );
    let net_id = f.players.get(2).unwrap().net_id;
    f.session.on_disconnected(2, Some(net_id));
    assert_eq!(f.session.effect_intensity(2, "Poisoned"), 0);
}

#[test]
fn giveloadout_replaces_the_inventory_with_the_roles_loadout() {
    let Some(mut f) = fixture(true) else { return };
    // A guard first, so there is something to replace.
    f.session.set_role(
        1,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.5,
        &mut rand::thread_rng(),
    );
    assert!(f.items(1).contains(&item::KEYCARD_GUARD));
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("giveloadout {} NtfCaptain", f.pid(1)),
            2.0
        )
        .unwrap(),
        "Done! Given NtfCaptain's loadout to 1 player!"
    );
    let items = f.items(1);
    assert_eq!(
        items,
        vec![
            item::KEYCARD_MTF_CAPTAIN,
            item::GUN_FRMG0,
            item::ADRENALINE,
            item::MEDKIT,
            item::GRENADE_HE,
            item::RADIO,
            item::ARMOR_HEAVY
        ]
    );
    // The role itself did not change.
    assert_eq!(f.session.role(1).unwrap().role, role::FACILITY_GUARD);
    // The reserve ammo is the captain's minus the FRMG0's starting magazine (100).
    assert_eq!(
        f.session
            .inventories()
            .unwrap()
            .reserve_ammo(1, item::AMMO_556),
        130
    );
    // Aliases work.
    assert!(
        f.run(
            &Sender::Console,
            &format!("grantloadout {} scientist", f.pid(2)),
            3.0
        )
        .unwrap()
        .starts_with("Done! Given Scientist's loadout")
    );
    assert_eq!(f.items(2), vec![item::KEYCARD_SCIENTIST, item::MEDKIT]);
}

#[test]
fn spawn_flags_control_the_reset() {
    let Some(mut f) = fixture(true) else { return };
    f.session.set_role(
        1,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.5,
        &mut rand::thread_rng(),
    );
    // Flags 2 (UseSpawnpoint only): AssignInventory is off, items are added on top.
    assert!(
        f.run(
            &Sender::Console,
            &format!("giveloadout {} scientist 2", f.pid(1)),
            2.0
        )
        .unwrap()
        .starts_with("Done!")
    );
    let items = f.items(1);
    assert!(items.contains(&item::KEYCARD_GUARD), "kept the guard items");
    assert!(
        items.contains(&item::KEYCARD_SCIENTIST),
        "added the loadout"
    );
    // Flags 1 (AssignInventory): reset.
    f.run(
        &Sender::Console,
        &format!("giveloadout {} scientist 1", f.pid(1)),
        3.0,
    );
    assert_eq!(f.items(1), vec![item::KEYCARD_SCIENTIST, item::MEDKIT]);
}

/// Repeated add-on-top grants (`giveloadout … 2`, no AssignInventory): existing
/// items keep their serials, new items get fresh unique serials, and grants stop
/// adding once the inventory holds 8 items (vanilla `ServerAddItem` returns null
/// at capacity, before generating a serial; extra loadout items are skipped).
#[test]
fn repeated_add_on_top_loadout_preserves_serials_and_stops_at_capacity() {
    let Some(mut f) = fixture(true) else { return };
    f.session.set_role(
        1,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.5,
        &mut rand::thread_rng(),
    );
    let before = f.session.inventories().unwrap().items(1);
    assert!(!before.is_empty(), "guard loadout present");
    for now in [2.0, 3.0] {
        assert!(
            f.run(
                &Sender::Console,
                &format!("giveloadout {} scientist 2", f.pid(1)),
                now,
            )
            .unwrap()
            .starts_with("Done!")
        );
    }
    let after = f.session.inventories().unwrap().items(1);
    assert_eq!(after.len(), (before.len() + 4).min(8), "{after:?}");
    for entry in &before {
        assert!(after.contains(entry), "lost original {entry:?}: {after:?}");
    }
    let mut serials: Vec<u16> = after.iter().map(|(s, _)| *s).collect();
    serials.sort_unstable();
    serials.dedup();
    assert_eq!(serials.len(), after.len(), "duplicate serials: {after:?}");
    let before_serials: Vec<u16> = before.iter().map(|(s, _)| *s).collect();
    for (serial, item_type) in &after {
        if !before_serials.contains(serial) {
            assert!(
                matches!(*item_type, item::KEYCARD_SCIENTIST | item::MEDKIT),
                "unexpected added item {item_type}: {after:?}"
            );
        }
    }
    // Only the granted items pair up: the guard's own starting medkit (already
    // in `before`) must not count against the scientist keycards just added.
    let added: Vec<_> = after
        .iter()
        .filter(|(serial, _)| !before_serials.contains(serial))
        .collect();
    let keycards = added
        .iter()
        .filter(|(_, t)| *t == item::KEYCARD_SCIENTIST)
        .count();
    let medkits = added.iter().filter(|(_, t)| *t == item::MEDKIT).count();
    assert!(
        medkits <= keycards,
        "medkits added without their keycard: {after:?}"
    );
}

#[test]
fn only_defined_roles_and_a_started_round_work() {
    let Some(mut f) = fixture(false) else { return };
    assert_eq!(
        f.run(&Sender::Console, "giveloadout 1 NtfCaptain", 0.5)
            .unwrap(),
        "Please start round before using this command."
    );
    let Some(mut f) = fixture(true) else { return };
    assert_eq!(
        f.run(&Sender::Console, "giveloadout 1 ClassD", 2.0)
            .unwrap(),
        "Specified role does not have a defined inventory."
    );
    assert_eq!(
        f.run(&Sender::Console, "giveloadout 1 Scp173", 2.0)
            .unwrap(),
        "Specified role does not have a defined inventory."
    );
    assert_eq!(
        f.run(&Sender::Console, "giveloadout 1 NotARole", 2.0)
            .unwrap(),
        "Invalid role ID / name."
    );
    // Missing arguments keep the usage text.
    assert!(
        f.run(&Sender::Console, "giveloadout 1", 2.0)
            .unwrap()
            .contains("provide at least 2 arguments")
    );
}

#[test]
fn giveloadout_requires_giving_items() {
    let Some(mut f) = fixture(true) else { return };
    let response = f
        .run(
            &Sender::Player(2),
            &format!("giveloadout {} scientist", f.pid(1)),
            2.0,
        )
        .unwrap();
    assert!(response.contains("You don't have permissions"));
    assert!(f.items(1).is_empty());
    // The permitted player may run it; a numeric role id works too (Scientist = 6).
    assert!(
        f.run(
            &Sender::Player(1),
            &format!("giveloadout {} 6", f.pid(2)),
            2.0
        )
        .unwrap()
        .starts_with("Done! Given Scientist's loadout")
    );
}

/// The RA client appends `(byte)RoleSpawnFlags` to `forcerole`; bit 0 grants the loadout and
/// bit 1 uses the spawnpoint. The two bits must never affect each other.
#[test]
fn forcerole_flags_control_the_spawnpoint_independently() {
    let Some(mut f) = fixture(true) else { return };
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.5,
        &mut rand::thread_rng(),
    );
    let far = [900.0, 2.0, 900.0];
    assert!(f.session.teleport(1, far, &mut f.server, 1.6));
    let pid = f.pid(1);

    // `UseSpawnpoint` off: the role changes but the FPC stays where it was.
    for flags in ["0", "1"] {
        let before = f.session.fpc_state(1).unwrap();
        let reply = f
            .run(
                &Sender::Console,
                &format!("forcerole {pid} ClassD {flags}"),
                2.0,
            )
            .unwrap();
        assert!(reply.starts_with("Done!"), "{reply}");
        assert_eq!(f.session.role(1).unwrap().role, role::CLASS_D);
        assert_eq!(
            f.session.role(1).unwrap().position,
            far,
            "flags {flags} must keep the current position"
        );
        assert_eq!(
            f.session.fpc_state(1).unwrap().position,
            before.position,
            "flags {flags} moved the FPC"
        );
        assert!(f.session.teleport(1, far, &mut f.server, 2.1));
    }

    // `UseSpawnpoint` on: the player moves to one of the ClassD spawnpoints.
    for flags in ["2", "3"] {
        assert!(f.session.teleport(1, far, &mut f.server, 2.5));
        let reply = f
            .run(
                &Sender::Console,
                &format!("forcerole {pid} ClassD {flags}"),
                2.6,
            )
            .unwrap();
        assert!(reply.starts_with("Done!"), "{reply}");
        let position = f.session.role(1).unwrap().position;
        let distance = position
            .iter()
            .zip(far)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f32>()
            .sqrt();
        assert!(
            distance > 100.0,
            "flags {flags} did not use a spawnpoint: {position:?}"
        );
    }
}

#[test]
fn forcerole_flags_control_the_loadout_independently() {
    let Some(mut f) = fixture(true) else { return };
    let pid = f.pid(1);
    let guard = |f: &mut Fixture| {
        f.session.set_role(
            1,
            role::FACILITY_GUARD,
            &f.players,
            &mut f.world,
            &mut f.server,
            1.5,
            &mut rand::thread_rng(),
        );
        f.items(1)
    };
    let guard_items = guard(&mut f);
    assert!(guard_items.contains(&item::KEYCARD_GUARD));

    // `AssignInventory` off: the old items survive the role change.
    for flags in ["0", "2"] {
        let reply = f
            .run(
                &Sender::Console,
                &format!("forcerole {pid} Scientist {flags}"),
                2.0,
            )
            .unwrap();
        assert!(reply.starts_with("Done!"), "{reply}");
        assert_eq!(f.session.role(1).unwrap().role, role::SCIENTIST);
        assert_eq!(f.items(1), guard_items, "flags {flags} reset the inventory");
        assert_eq!(guard(&mut f), guard_items);
    }

    // `AssignInventory` on: the Scientist loadout replaces them. An invalid byte, as in C#
    // `ProvideRoleFlag`, falls back to `RoleSpawnFlags.All`.
    for flags in ["1", "3", "255", "not-a-byte"] {
        guard(&mut f);
        let reply = f
            .run(
                &Sender::Console,
                &format!("forcerole {pid} Scientist {flags}"),
                3.0,
            )
            .unwrap();
        assert!(reply.starts_with("Done!"), "{reply}");
        assert_eq!(
            f.items(1),
            vec![item::KEYCARD_SCIENTIST, item::MEDKIT],
            "flags {flags} did not grant the loadout"
        );
    }
}

#[test]
fn forcerole_flags_apply_to_scps_spectators_and_dummies() {
    let Some(mut f) = fixture(true) else { return };
    let pid = f.pid(1);
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("forcerole {pid} NotARole 0"),
            1.5
        )
        .unwrap(),
        "Invalid role ID / name."
    );

    // An SCP has no starting inventory; with flags 0 even its position is untouched.
    f.session.set_role(
        1,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.5,
        &mut rand::thread_rng(),
    );
    let far = [700.0, 2.0, -700.0];
    assert!(f.session.teleport(1, far, &mut f.server, 1.6));
    let items_before = f.items(1);
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {pid} {} 0", role::SCP_173),
            2.0,
        )
        .unwrap();
    assert!(reply.starts_with("Done!"), "{reply}");
    assert_eq!(f.session.role(1).unwrap().role, role::SCP_173);
    assert_eq!(f.session.role(1).unwrap().position, far);
    assert_eq!(
        f.items(1),
        items_before,
        "AssignInventory off must not change the items of an SCP either"
    );

    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {pid} {} 0", role::SPECTATOR),
            2.5,
        )
        .unwrap();
    assert!(reply.starts_with("Done!"), "{reply}");
    assert_eq!(f.session.role(1).unwrap().role, role::SPECTATOR);

    // Dummies go through the same `ServerSetRole` path; flags are still honoured.
    f.run(&Sender::Console, "dummy spawn RoleTarget", 3.0)
        .unwrap();
    let dummy = f.players.dummies()[0];
    let dummy_pid = f.players.get(dummy).unwrap().player_id;
    f.session.set_role(
        dummy,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        3.1,
        &mut rand::thread_rng(),
    );
    let dummy_far = [600.0, 2.0, 600.0];
    assert!(f.session.teleport(dummy, dummy_far, &mut f.server, 3.2));
    let dummy_items = f.items(dummy);
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {dummy_pid} ClassD 0"),
            3.5,
        )
        .unwrap();
    assert!(reply.starts_with("Done!"), "{reply}");
    assert_eq!(f.session.role(dummy).unwrap().role, role::CLASS_D);
    assert_eq!(f.session.role(dummy).unwrap().position, dummy_far);
    assert_eq!(f.items(dummy), dummy_items);
}

/// The query arrives from the RA client as `forcerole <ids>. <role> <byte>` and reaches every
/// observer as `PlayerRoles.RoleSyncInfo`; the flags must not change that wire format.
#[test]
fn forcerole_flags_keep_the_role_sync_wire_format() {
    let Some(mut f) = fixture(true) else { return };
    f.server.flush(2.0);
    while f.server.poll_transmit().is_some() {}
    let net_id = f.players.get(1).unwrap().net_id;
    let pid = f.pid(1);
    assert!(
        f.run(
            &Sender::Console,
            &format!("forcerole {pid}. Scientist 0"),
            2.1
        )
        .unwrap()
        .starts_with("Done!")
    );
    f.server.flush(2.2);
    let mut receivers = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id == mirror_proto::message_id("PlayerRoles.RoleSyncInfo") {
                let mut reader = NetworkReader::new(payload);
                if reader.read_u32().unwrap() == net_id
                    && reader.read_i8().unwrap() == role::SCIENTIST
                {
                    receivers.push(tx.conn);
                }
            }
        }
    }
    receivers.sort_unstable();
    assert_eq!(receivers, [1, 2], "observers did not get the forced role");
}

/// The Role Management menu of the official 14.2.9 client (`RoleManagementMenu.BuildCommand`)
/// appends one byte to `forcerole`: bit 0 is `ToggleResetInventory` (Grant Loadout), bit 1 is
/// `ToggleSpawnpoint` (Use Spawnpoint). Exercise that exact wire text through the Remote Admin
/// channel with a player sender, so neither the privileged console nor a direct `ServerSetRole`
/// call can hide a parsing or permission regression.
#[test]
fn ra_role_management_menu_flags_change_the_real_player_state() {
    let Some(mut f) = fixture(true) else { return };
    let admin = Sender::Player(1);
    f.roles.get_mut(1).unwrap().permissions |= perm::FORCECLASS_WITHOUT_RESTRICTIONS;
    let target_pid = f.pid(2);
    let target_net = f.players.get(2).unwrap().net_id;
    let far = [800.0, 2.0, -800.0];

    for flags in [0u8, 1, 2, 3] {
        let grant = flags & 1 != 0;
        let spawnpoint = flags & 2 != 0;
        f.session.set_role(
            2,
            role::FACILITY_GUARD,
            &f.players,
            &mut f.world,
            &mut f.server,
            2.0,
            &mut rand::thread_rng(),
        );
        assert!(f.session.teleport(2, far, &mut f.server, 2.1));
        let guard_items = f.items(2);

        // `RoleElement.Value` is the role name and the menu appends ` flags` after the target IDs.
        let now = 3.0 + f32::from(flags) as f64;
        // Drop the role sync caused by the setup itself, then inspect only the RA command.
        let _ = f.role_sync_receivers(target_net, role::CLASS_D, now - 0.05);
        f.run_ra(
            &admin,
            &format!("forcerole {target_pid}. ClassD {flags}"),
            now,
        );
        assert_eq!(
            f.role_sync_receivers(target_net, role::CLASS_D, now + 0.01),
            vec![1, 2],
            "flags {flags} did not send the new role to every observer"
        );

        assert_eq!(
            f.session.role(2).unwrap().role,
            role::CLASS_D,
            "flags {flags} did not assign the role"
        );
        let position = f.session.role(2).unwrap().position;
        if spawnpoint {
            let distance = position
                .iter()
                .zip(far)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f32>()
                .sqrt();
            assert!(distance > 100.0, "flags {flags} ignored Use Spawnpoint");
        } else {
            assert_eq!(position, far, "flags {flags} moved the player anyway");
        }
        if grant {
            // `StartingInventories.DefinedInventories` gives ClassD an empty loadout: granting
            // it must clear the guard's items instead of inventing a keycard.
            assert_eq!(
                f.items(2),
                Vec::<i32>::new(),
                "flags {flags} ignored Grant Loadout"
            );
        } else {
            assert_eq!(f.items(2), guard_items, "flags {flags} reset the inventory");
        }
    }
}

/// The same RA text and flags must work for non-human roles and for networked dummies. SCPs and
/// Spectators have no starting inventory, so `Grant Loadout` clears the previous items; a
/// Spectator also has no spawnpoint, so `Use Spawnpoint` leaves its position alone.
#[test]
fn ra_role_management_menu_flags_apply_to_scps_spectators_and_dummies() {
    let Some(mut f) = fixture(true) else { return };
    let admin = Sender::Player(1);
    let permissions = perm::FORCECLASS_WITHOUT_RESTRICTIONS | perm::FACILITY_MANAGEMENT;
    f.roles.get_mut(1).unwrap().permissions |= permissions;
    let far = [750.0, 2.0, -750.0];

    for (r, has_spawnpoint) in [(role::SCP_173, true), (role::SPECTATOR, false)] {
        for flags in [0u8, 1, 2, 3] {
            f.session.set_role(
                2,
                role::FACILITY_GUARD,
                &f.players,
                &mut f.world,
                &mut f.server,
                2.0,
                &mut rand::thread_rng(),
            );
            assert!(f.session.teleport(2, far, &mut f.server, 2.1));
            let guard_items = f.items(2);
            assert!(guard_items.contains(&item::KEYCARD_GUARD));

            f.run_ra(
                &admin,
                &format!("forcerole {}. {} {flags}", f.pid(2), role_name(r)),
                3.0 + f32::from(flags) as f64,
            );

            assert_eq!(
                f.session.role(2).unwrap().role,
                r,
                "flags {flags} did not assign {r}"
            );
            let position = f.session.role(2).unwrap().position;
            if has_spawnpoint && flags & 2 != 0 {
                let distance = position
                    .iter()
                    .zip(far)
                    .map(|(a, b)| (a - b).powi(2))
                    .sum::<f32>()
                    .sqrt();
                assert!(distance > 100.0, "flags {flags} ignored the SCP spawnpoint");
            } else {
                assert_eq!(position, far, "flags {flags} moved {r} unexpectedly");
            }
            if flags & 1 != 0 {
                assert_eq!(
                    f.items(2),
                    Vec::<i32>::new(),
                    "flags {flags} ignored Grant Loadout for {r}"
                );
            } else {
                assert_eq!(
                    f.items(2),
                    guard_items,
                    "flags {flags} reset the inventory of {r}"
                );
            }
        }
    }

    f.run_ra(&admin, "dummy spawn FlagsDummy", 8.0);
    let dummy = *f.players.dummies().last().expect("dummy was not spawned");
    let dummy_pid = f.players.get(dummy).unwrap().player_id;
    for flags in [0u8, 1, 2, 3] {
        f.session.set_role(
            dummy,
            role::FACILITY_GUARD,
            &f.players,
            &mut f.world,
            &mut f.server,
            8.1,
            &mut rand::thread_rng(),
        );
        assert!(f.session.teleport(dummy, far, &mut f.server, 8.2));
        let guard_items = f.items(dummy);

        f.run_ra(
            &admin,
            &format!("forcerole {dummy_pid} ClassD {flags}"),
            9.0 + f32::from(flags) as f64,
        );

        assert_eq!(
            f.session.role(dummy).unwrap().role,
            role::CLASS_D,
            "flags {flags} did not assign the dummy's role"
        );
        let position = f.session.role(dummy).unwrap().position;
        if flags & 2 != 0 {
            let distance = position
                .iter()
                .zip(far)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f32>()
                .sqrt();
            assert!(
                distance > 100.0,
                "flags {flags} ignored the dummy spawnpoint"
            );
        } else {
            assert_eq!(position, far, "flags {flags} moved the dummy anyway");
        }
        if flags & 1 != 0 {
            assert_eq!(
                f.items(dummy),
                Vec::<i32>::new(),
                "flags {flags} ignored Grant Loadout for the dummy"
            );
        } else {
            assert_eq!(
                f.items(dummy),
                guard_items,
                "flags {flags} reset the dummy's inventory"
            );
        }
    }
}

fn role_name(r: i8) -> &'static str {
    match r {
        role::SCP_173 => "Scp173",
        role::SPECTATOR => "Spectator",
        _ => "ClassD",
    }
}

/// `Scp1509ReceivedStatusCommand` is a hidden GameConsole dump of the server's real
/// `ResurrectStatuses`, not a fixed text reply. Need the extracted item data for the SCP-1509
/// template.
#[test]
fn scp1509_console_command_dumps_real_resurrect_statuses() {
    let Some(mut f) = fixture(true) else { return };
    assert_eq!(
        f.console("1509", 1.0),
        vec!["[1509] Start\n[1509] End\n"],
        "an empty dictionary still prints both markers"
    );

    let mut effects = Vec::new();
    {
        let inventories = f.session.inventories_mut().unwrap();
        inventories.scp1509s.on_added(9, AddReason::AdminCommand);
        inventories.scp1509s.on_added(4, AddReason::AdminCommand);
        inventories
            .scp1509s
            .set_can_resurrect(9, true, &mut effects);
    }
    assert_eq!(
        f.console("1509", 2.0),
        vec!["[1509] Start\n4:False\n9:True\n[1509] End\n"],
        "the command must read the actual serials and bool values"
    );
}

/// Drains RoleSyncInfo packets for `(net_id, role)`; returns `(receiver, payload)` pairs.
fn drain_role_syncs(f: &mut Fixture, net_id: u32, r: i8, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
    f.server.flush(now);
    let sync_id = mirror_proto::message_id("PlayerRoles.RoleSyncInfo");
    let mut out = Vec::new();
    while let Some(tx) = f.server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id != sync_id {
                continue;
            }
            let mut reader = NetworkReader::new(payload);
            if reader.read_u32().ok() == Some(net_id) && reader.read_i8().ok() == Some(r) {
                out.push((tx.conn, payload.to_vec()));
            }
        }
    }
    out
}

/// The 15.0 `ShowIntroScreen` bit travels in the owner's spawn flags byte
/// (`PlayerRoleBase.Serialize`), independently of spawnpoint and inventory:
/// bit-only must preserve position, yaw and items of a regular SCP, while
/// observers never receive the byte.
#[test]
fn ra_forcerole_intro_screen_bit_is_independent() {
    let Some(mut f) = fixture(true) else { return };
    let target_pid = f.pid(2);
    let target_net = f.players.get(2).unwrap().net_id;
    let far = [800.0, 2.0, -800.0];

    for (flags, expect_moved) in [
        (SPAWN_SHOW_INTRO_SCREEN, false),
        (SPAWN_SHOW_INTRO_SCREEN | SPAWN_USE_SPAWNPOINT, true),
    ] {
        f.session.set_role(
            2,
            role::FACILITY_GUARD,
            &f.players,
            &mut f.world,
            &mut f.server,
            2.0,
            &mut rand::thread_rng(),
        );
        assert!(f.session.teleport(2, far, &mut f.server, 2.1));
        let yaw_before = f.session.view_yaw(2, f.session.role(2).unwrap().yaw);
        let guard_items = f.items(2);
        let _ = drain_role_syncs(&mut f, target_net, role::FACILITY_GUARD, 2.2);

        let query = format!("forcerole {target_pid}. SCP173 {flags}");
        assert!(
            f.run(&Sender::Console, &query, 3.0)
                .unwrap()
                .starts_with("Done!"),
            "flags {flags}"
        );
        let syncs = drain_role_syncs(&mut f, target_net, role::SCP_173, 3.1);
        let owner = syncs.iter().find(|(c, _)| *c == 2).expect("owner sync");
        let observer = syncs.iter().find(|(c, _)| *c == 1).expect("observer sync");
        // Net id (4) + role (1), then the owner's flags byte; observers have none.
        assert_eq!(owner.1[5], flags, "flags {flags} owner byte");
        assert_eq!(
            owner.1.len(),
            observer.1.len() + 1,
            "flags {flags}: only the owner carries the spawn flags byte"
        );
        assert_eq!(f.session.role(2).unwrap().spawn_flags, flags);

        let position = f.session.role(2).unwrap().position;
        if expect_moved {
            let distance = position
                .iter()
                .zip(far)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f32>()
                .sqrt();
            assert!(distance > 100.0, "flags {flags} ignored Use Spawnpoint");
        } else {
            assert_eq!(position, far, "flags {flags} moved the player anyway");
            assert_eq!(
                f.session.role(2).unwrap().yaw,
                yaw_before,
                "flags {flags} rotated the view anyway"
            );
        }
        assert_eq!(
            f.items(2),
            guard_items,
            "flags {flags} touched the inventory without AssignInventory"
        );
    }

    // No byte argument: `ProvideRoleFlag` defaults to `All` (0xFF on the wire).
    f.session.set_role(
        2,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        4.0,
        &mut rand::thread_rng(),
    );
    let _ = drain_role_syncs(&mut f, target_net, role::FACILITY_GUARD, 4.1);
    assert!(
        f.run(
            &Sender::Console,
            &format!("forcerole {target_pid}. SCP173"),
            5.0
        )
        .unwrap()
        .starts_with("Done!")
    );
    let syncs = drain_role_syncs(&mut f, target_net, role::SCP_173, 5.1);
    let owner = syncs.iter().find(|(c, _)| *c == 2).expect("owner sync");
    assert_eq!(owner.1[5], u8::MAX, "default flags byte must be All");
    assert_eq!(f.session.role(2).unwrap().spawn_flags, u8::MAX);
}

/// Without a disguise registry RA must refuse SCP-953 outright (no role change);
/// with valid data the same command assigns it normally.
#[test]
fn ra_forcerole_scp953_requires_the_disguise_registry() {
    let Some(mut f) = fixture(true) else { return };
    let target_pid = f.pid(2);
    let before = f.session.role(2).unwrap().role;
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {target_pid}. SCP953"),
            2.0,
        )
        .unwrap();
    assert!(
        reply.contains("unavailable"),
        "expected an explicit refusal, got: {reply}"
    );
    assert_eq!(
        f.session.role(2).unwrap().role,
        before,
        "a refused forcerole must not change the role"
    );

    // Register valid SCP-953 data; the same command now assigns the role.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let disguises_path = root.join("world/disguises.json");
    if !disguises_path.exists() {
        return;
    }
    let disguises = serde_json::from_str::<serde_json::Value>(
        &std::fs::read_to_string(&disguises_path).unwrap(),
    )
    .ok()
    .and_then(|v| serde_json::from_value(v.get("disguises")?.clone()).ok())
    .expect("disguises.json must parse");
    let params = sl_game::scp953::Scp953Params::from_roles(&f.roles_data, disguises)
        .expect("SCP-953 params");
    f.session.set_scp953(params);
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {target_pid}. SCP953"),
            3.0,
        )
        .unwrap();
    assert!(reply.starts_with("Done!"), "expected success, got: {reply}");
    assert_eq!(f.session.role(2).unwrap().role, role::SCP_953);
}

/// The Chaos car is relay-only: without its extracted data RA refuses it; with
/// data, forcerole assigns it, its frames rebroadcast unchanged to observers,
/// and a server teleport reaches the owner as a position-override RPC.
#[test]
fn ra_forcerole_chaoscar_requires_data_and_relays_frames() {
    use mirror_proto::NetworkWriter;
    use sl_game::subroutines::SubroutineMessage;

    let Some(mut f) = fixture(true) else { return };
    let target_pid = f.pid(2);
    let before = f.session.role(2).unwrap().role;
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {target_pid}. DrivableChaosCar"),
            2.0,
        )
        .unwrap();
    assert!(
        reply.contains("unavailable"),
        "expected an explicit refusal, got: {reply}"
    );
    assert_eq!(f.session.role(2).unwrap().role, before);

    let params = sl_game::chaoscar::ChaosCarParams::from_roles(&f.roles_data)
        .expect("ChaosCar params from extracted roles");
    f.session.set_chaoscar(params);
    let reply = f
        .run(
            &Sender::Console,
            &format!("forcerole {target_pid}. DrivableChaosCar"),
            3.0,
        )
        .unwrap();
    assert!(reply.starts_with("Done!"), "expected success, got: {reply}");
    assert_eq!(f.session.role(2).unwrap().role, role::DRIVABLE_CHAOS_CAR);

    // One well-formed frame (Vector3 + Quaternion + bool + float) rebroadcasts.
    let mut w = NetworkWriter::new();
    w.write_f32(1.0)
        .write_f32(2.0)
        .write_f32(3.0)
        .write_f32(0.0)
        .write_f32(0.0)
        .write_f32(0.0)
        .write_f32(1.0)
        .write_bool(true)
        .write_f32(-0.25);
    let frame = w.into_bytes();
    let msg = SubroutineMessage {
        index: params.synchronizer,
        target: target_pid,
        role: role::DRIVABLE_CHAOS_CAR,
        payload: frame.clone(),
    };
    let mut packet = NetworkWriter::new();
    msg.write(&mut packet);
    f.session
        .on_subroutine(
            2,
            packet.as_bytes(),
            &f.players,
            &mut f.world,
            &mut f.server,
            3.1,
        )
        .unwrap();
    f.server.flush(3.1);
    let mut relayed = false;
    while let Some(tx) = f.server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id != mirror_proto::message_id(sl_game::subroutines::SUBROUTINE_MESSAGE) {
                continue;
            }
            let rpc = SubroutineMessage::read(&mut NetworkReader::new(payload)).unwrap();
            if tx.conn == 1 && rpc.index == params.synchronizer && rpc.payload == frame {
                relayed = true;
            }
        }
    }
    assert!(relayed, "the frame must rebroadcast to observers unchanged");

    // A malformed frame is rejected without a panic.
    let bad = SubroutineMessage {
        payload: vec![0u8; 10],
        ..msg
    };
    let mut packet = NetworkWriter::new();
    bad.write(&mut packet);
    assert!(
        f.session
            .on_subroutine(
                2,
                packet.as_bytes(),
                &f.players,
                &mut f.world,
                &mut f.server,
                3.2,
            )
            .is_err(),
        "a short frame must be rejected"
    );

    // Teleport reaches the owner as a position-override RPC.
    while f.server.poll_transmit().is_some() {}
    assert!(
        f.session
            .teleport(2, [10.0, 20.0, 30.0], &mut f.server, 3.3)
    );
    assert_eq!(f.session.role(2).unwrap().position, [10.0, 20.0, 30.0]);
    f.server.flush(3.3);
    let mut overridden = false;
    while let Some(tx) = f.server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id != mirror_proto::message_id(sl_game::subroutines::SUBROUTINE_MESSAGE) {
                continue;
            }
            let rpc = SubroutineMessage::read(&mut NetworkReader::new(payload)).unwrap();
            if tx.conn == 2 && rpc.index == params.position_override && rpc.payload.len() == 12 {
                let mut r = NetworkReader::new(&rpc.payload);
                overridden = r.read_f32() == Ok(10.0)
                    && r.read_f32() == Ok(20.0)
                    && r.read_f32() == Ok(30.0);
            }
        }
    }
    assert!(overridden, "the owner must receive the position override");
}

/// Exercises the owner's real subroutine command and the explicit Ready handoff.
#[test]
fn chaoscar_settings_reach_each_ready_peer_but_do_not_replay_after_exit() {
    use mirror_proto::NetworkWriter;
    use sl_game::subroutines::{SUBROUTINE_MESSAGE, SubroutineMessage};

    let Some(mut f) = fixture(true) else { return };
    let params = sl_game::chaoscar::ChaosCarParams::from_roles(&f.roles_data).unwrap();
    f.session.set_chaoscar(params);
    let driver = f.pid(2);
    assert!(
        f.run(
            &Sender::Console,
            &format!("forcerole {driver}. DrivableChaosCar"),
            2.0
        )
        .unwrap()
        .starts_with("Done!")
    );
    let send = |f: &mut Fixture, index, payload: Vec<u8>, now| {
        let mut w = NetworkWriter::new();
        SubroutineMessage {
            index,
            target: driver,
            role: role::DRIVABLE_CHAOS_CAR,
            payload,
        }
        .write(&mut w);
        f.session.on_subroutine(
            2,
            w.as_bytes(),
            &f.players,
            &mut f.world,
            &mut f.server,
            now,
        )
    };
    let read = |f: &mut Fixture, now| {
        let mut cars = Vec::new();
        let mut delivered = Vec::new();
        f.server.flush(now);
        while let Some(tx) = f.server.poll_transmit() {
            for packet in unbatch(&tx.data).unwrap().1 {
                delivered.push(tx.conn);
                let (id, payload) = unpack(packet).unwrap();
                if id == mirror_proto::message_id(SUBROUTINE_MESSAGE) {
                    let msg = SubroutineMessage::read(&mut NetworkReader::new(payload)).unwrap();
                    if msg.role == role::DRIVABLE_CHAOS_CAR && msg.target == driver {
                        cars.push((tx.conn, msg.index, msg.payload));
                    }
                }
            }
        }
        (cars, delivered)
    };
    let join = |f: &mut Fixture, peer, now| {
        f.server.on_connected(peer, now);
        f.world.on_ready(&mut f.server, peer, now);
        f.players
            .on_add_player(&mut f.world, &mut f.server, peer, now)
            .unwrap()
            .unwrap();
        f.session.on_player_added(peer);
        f.roles.on_player_added(peer);
        f.join_order.push(peer);
        f.session
            .on_ready_client(peer, &f.players, &mut f.world, &mut f.server, now);
    };
    read(&mut f, 2.0);
    for len in [12, 17] {
        assert!(send(&mut f, params.settings, vec![0; len], 2.1).is_err());
    }
    assert!(read(&mut f, 2.1).0.is_empty());
    let mut input = NetworkWriter::new();
    input
        .write_bool(true)
        .write_f32(9.0)
        .write_f32(-1.0)
        .write_f32(14000.0);
    assert_eq!(input.as_bytes().len(), 13);
    send(&mut f, params.settings, input.into_bytes(), 2.2).unwrap();
    let mut expected = NetworkWriter::new();
    expected
        .write_bool(true)
        .write_f32(2.0)
        .write_f32(0.0)
        .write_f32(10000.0);
    let (mut cars, _) = read(&mut f, 2.2);
    cars.sort_by_key(|r| r.0);
    assert_eq!(
        cars,
        vec![
            (1, params.settings, expected.as_bytes().to_vec()),
            (2, params.settings, expected.into_bytes())
        ]
    );
    // Vanilla settings and frames send an RPC on the next owner command, not on Ready.
    // Prove the new spectator really joined a live car and gets both subsequent relays.
    join(&mut f, 3, 2.4);
    let (replay, init) = read(&mut f, 2.4);
    assert!(
        init.contains(&3),
        "new client never entered the live-car session"
    );
    assert!(replay.is_empty(), "unexpected replay on Ready: {replay:?}");
    let mut settings = NetworkWriter::new();
    settings
        .write_bool(false)
        .write_f32(0.75)
        .write_f32(500.0)
        .write_f32(250.0);
    let mut frame = NetworkWriter::new();
    frame
        .write_f32(5.0)
        .write_f32(2.0)
        .write_f32(-8.0)
        .write_f32(0.0)
        .write_f32(0.0)
        .write_f32(0.0)
        .write_f32(1.0)
        .write_bool(true)
        .write_f32(-0.25);
    for (index, bytes, now) in [
        (params.settings, settings.into_bytes(), 2.5),
        (params.synchronizer, frame.into_bytes(), 2.6),
    ] {
        send(&mut f, index, bytes.clone(), now).unwrap();
        let (mut current, _) = read(&mut f, now);
        current.sort_by_key(|r| r.0);
        assert_eq!(
            current,
            vec![
                (1, index, bytes.clone()),
                (2, index, bytes.clone()),
                (3, index, bytes)
            ]
        );
    }
    assert!(
        f.run(
            &Sender::Console,
            &format!("forcerole {driver}. ClassD"),
            3.0
        )
        .unwrap()
        .starts_with("Done!")
    );
    assert_eq!(f.session.role(2).unwrap().role, role::CLASS_D);
    read(&mut f, 3.0);
    let late = 4;
    join(&mut f, late, 3.1);
    let ready = f.ready();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 3.2);
    let (cars, delivered) = read(&mut f, 3.2);
    assert!(
        delivered.contains(&late),
        "new client never received initialization"
    );
    assert!(
        cars.iter().all(|(receiver, _, _)| *receiver != late),
        "stale car relay: {cars:?}"
    );
}

/// Without `UseSpawnpoint` the player's view direction (yaw and pitch) survives
/// a general role change: position stays, yaw stays, and the next FPC sync the
/// observer receives still carries the client's pitch. With the flag the fresh
/// movement module starts at pitch 0 (sync value 32768).
#[test]
fn spawn_without_spawnpoint_preserves_yaw_and_pitch() {
    use mirror_proto::NetworkWriter;
    use sl_game::fpc::{FPC_POSITION, SyncData};

    let Some(mut f) = fixture(true) else { return };
    let target_pid = f.pid(2);
    let far = [800.0, 2.0, -800.0];
    for (target_role, flags, expect_pitch_reset) in [
        (
            role::CLASS_D,
            SPAWN_ASSIGN_INVENTORY | SPAWN_SHOW_INTRO_SCREEN,
            false,
        ),
        (
            role::SCP_173,
            SPAWN_ASSIGN_INVENTORY | SPAWN_SHOW_INTRO_SCREEN,
            false,
        ),
        (
            role::SCP_173,
            SPAWN_USE_SPAWNPOINT | SPAWN_SHOW_INTRO_SCREEN,
            true,
        ),
    ] {
        f.session.set_role(
            2,
            role::FACILITY_GUARD,
            &f.players,
            &mut f.world,
            &mut f.server,
            2.0,
            &mut rand::thread_rng(),
        );
        assert!(f.session.teleport(2, far, &mut f.server, 2.1));
        // A nonzero pitch (and a distinctive yaw) from the client.
        let mut packet = NetworkWriter::new();
        SyncData {
            movement_state: 1,
            position: None,
            rotation: Some((1000, 30000)),
            custom: false,
        }
        .write(&mut packet);
        assert!(f.session.on_fpc_from_client(2, packet.as_bytes()));
        let yaw_before = f.session.view_yaw(2, f.session.role(2).unwrap().yaw);
        let role_name = match target_role {
            role::CLASS_D => "ClassD",
            _ => "SCP173",
        };
        let reply = f
            .run(
                &Sender::Console,
                &format!("forcerole {target_pid}. {role_name} {flags}"),
                3.0,
            )
            .unwrap();
        assert!(reply.starts_with("Done!"), "flags {flags}: {reply}");
        assert_eq!(f.session.role(2).unwrap().role, target_role);
        if !expect_pitch_reset {
            assert_eq!(f.session.role(2).unwrap().position, far, "flags {flags}");
            assert_eq!(f.session.role(2).unwrap().yaw, yaw_before, "flags {flags}");
        }
        // The next FPC update to the observer carries the (preserved or reset) pitch.
        let ready = f.ready();
        f.session
            .update(&f.players, &mut f.world, &mut f.server, &ready, 3.1);
        f.server.flush(3.1);
        let mut pitch = None;
        let mut owner_yaw = None;
        let target_net = f.players.get(2).unwrap().net_id;
        while let Some(tx) = f.server.poll_transmit() {
            for message in unbatch(&tx.data).unwrap().1 {
                let (id, payload) = unpack(message).unwrap();
                if id == mirror_proto::message_id(sl_game::roles::ROLE_SYNC_INFO)
                    && tx.conn == 2
                    && payload.starts_with(&target_net.to_le_bytes())
                    && payload.get(4) == Some(&(target_role as u8))
                {
                    owner_yaw = Some(u16::from_le_bytes(
                        payload[payload.len() - 2..].try_into().unwrap(),
                    ));
                }
                if id != mirror_proto::message_id(FPC_POSITION) || tx.conn != 1 {
                    continue;
                }
                let mut reader = NetworkReader::new(payload);
                let Ok(count) = reader.read_u16() else {
                    continue;
                };
                for _ in 0..count {
                    if reader.read_u8().is_err() {
                        break;
                    }
                    if let Ok(sync) = SyncData::read(&mut reader)
                        && let Some((_, v)) = sync.rotation
                    {
                        pitch = Some(v);
                    }
                }
            }
        }
        if !expect_pitch_reset {
            assert_eq!(
                owner_yaw,
                Some(1000),
                "the owner gets its last client yaw, not the old spawn yaw"
            );
        }
        assert_eq!(
            pitch,
            Some(if expect_pitch_reset { 32768 } else { 30000 }),
            "flags {flags}: pitch after the role change"
        );
    }
}
