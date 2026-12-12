//! `DisarmCommand` and `ReleaseCommand` through the Remote Admin dispatcher: admin custody
//! uses the disarmer-0 sentinel, drops everything, persists across updates (no distance or
//! weapon checks), ends on release or a role change, and never lets a player release an
//! admin-disarmed target through the ordinary disarm message. Needs the extracted data.

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch};
use sl_admin::permissions::perm;
use sl_game::admin::{self, Ctx, HandlerKind, Handlers, Requests, Sender, ServerInfo, ServerRoles};
use sl_game::auth::{AuthSettings, Authentication};
use sl_game::disarming;
use sl_game::doors::Doors;
use sl_game::inventory::{Inventories, ItemData};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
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
}

fn fixture() -> Option<Fixture> {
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
        SessionConfig {
            // The queue 4,0,1 gives an SCP, a Class-D and a guard: connection 2 is the Class-D.
            team_queue: "401".into(),
            ..Default::default()
        },
        schema.clone(),
        spawnpoints,
        Waypoints::default(),
        None,
        20,
    );
    session.set_inventories(Inventories::new(items));
    // Pickup templates so dropped items spawn (`ServerDropEverything`).
    let db = sl_world::ItemDatabase::load(&paths[4], &paths[0]).unwrap();
    for (&id, item) in &db.available(0) {
        if let Some(template) = item
            .pickup
            .as_ref()
            .and_then(|p| p.asset_id)
            .and_then(|id| templates.prefabs.get(&id))
        {
            session.add_pickup_template(id, template.clone(), Some(item.weight.kg()));
        }
    }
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
    // Player 1 manages players; player 2 does not.
    let p1 = roles.get_mut(1).unwrap();
    p1.permissions = perm::PLAYERS_MANAGEMENT;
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
    };
    let ready = f.ready();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 0.0);
    f.session.force_start(&mut f.world, 0.0);
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &ready, 1.0);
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

    fn update(&mut self, now: f64) {
        let ready = self.ready();
        self.session.update(
            &self.players,
            &mut self.world,
            &mut self.server,
            &ready,
            now,
        );
    }

    /// The last DisarmedPlayersListMessage sent to `conn`: (target net id, disarmer net id).
    fn last_list(&mut self, conn: ConnectionId, now: f64) -> Option<Vec<(u32, u32)>> {
        self.server.flush(now);
        let wanted = message_id(disarming::LIST);
        let mut last = None;
        while let Some(t) = self.server.poll_transmit() {
            if t.conn != conn {
                continue;
            }
            for m in unbatch(&t.data).unwrap().1 {
                if let Ok((id, payload)) = mirror_proto::unpack(m)
                    && id == wanted
                {
                    let mut r = NetworkReader::new(payload);
                    let count = r.read_u8().unwrap();
                    let mut entries = Vec::new();
                    for _ in 0..count {
                        entries.push((r.read_u32().unwrap(), r.read_u32().unwrap()));
                    }
                    last = Some(entries);
                }
            }
        }
        last
    }

    fn human(&self) -> ConnectionId {
        *self
            .join_order
            .iter()
            .find(|&&c| {
                self.session
                    .role(c)
                    .is_some_and(|r| sl_game::roles::is_human(r.role))
            })
            .expect("a human player")
    }

    fn player_id(&self, conn: ConnectionId) -> i32 {
        self.players.get(conn).unwrap().player_id
    }
}

#[test]
fn disarm_drops_everything_and_sends_the_admin_entry() {
    let Some(mut f) = fixture() else { return };
    // A deterministic guard with the starting loadout (Class-D has none).
    let target = 2;
    f.session.set_role(
        target,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.5,
        &mut rand::thread_rng(),
    );
    let target_net = f.players.get(target).unwrap().net_id;
    assert!(!f.session.inventories().unwrap().items(target).is_empty());
    let ids: Vec<String> = f
        .join_order
        .iter()
        .map(|&c| f.player_id(c).to_string())
        .collect();
    assert_eq!(
        f.run(&Sender::Console, &format!("disarm {}", ids.join(".")), 2.0)
            .unwrap(),
        "Done! The request affected 2 players!"
    );
    // Both players disarmed; the entries carry disarmer 0.
    let list = f.last_list(1, 2.0).expect("list sent");
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|(_, disarmer)| *disarmer == 0));
    assert!(list.iter().any(|(t, _)| *t == target_net));
    assert!(f.session.is_disarmed(target));
    // Everything dropped: the inventory is empty.
    assert!(f.session.inventories().unwrap().items(target).is_empty());
    // The entry survives updates: no distance or weapon checks for disarmer 0.
    f.update(10.0);
    f.update(60.0);
    assert!(f.session.is_disarmed(target));
}

#[test]
fn release_frees_the_player_without_returning_items() {
    let Some(mut f) = fixture() else { return };
    let target = f.human();
    let other = *f.join_order.iter().find(|&&c| c != target).unwrap();
    let ids: Vec<String> = f
        .join_order
        .iter()
        .map(|&c| f.player_id(c).to_string())
        .collect();
    f.run(&Sender::Console, &format!("disarm {}", ids.join(".")), 2.0);
    let _ = f.last_list(1, 2.0);
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!("release {}", f.player_id(target)),
            3.0
        )
        .unwrap(),
        "Done! The request affected 1 player!"
    );
    assert!(!f.session.is_disarmed(target));
    assert!(f.session.inventories().unwrap().items(target).is_empty());
    // The updated list went out; the other player stays disarmed.
    let list = f.last_list(1, 3.0).expect("list sent");
    assert_eq!(list.len(), 1);
    // The `free` alias works too.
    f.run(
        &Sender::Console,
        &format!("free {}", f.player_id(other)),
        4.0,
    );
    assert!(f.last_list(1, 4.0).expect("list sent").is_empty());
}

#[test]
fn disarm_and_release_require_players_management() {
    let Some(mut f) = fixture() else { return };
    let target = f.human();
    let tid = f.player_id(target);
    for cmd in [format!("disarm {tid}"), format!("release {tid}")] {
        let response = f.run(&Sender::Player(2), &cmd, 2.0).unwrap();
        assert!(response.contains("You don't have permissions"));
    }
    assert!(!f.session.is_disarmed(target));
    // The permitted player may run them; missing arguments keep the usage text.
    assert!(
        f.run(&Sender::Player(1), "disarm", 2.0)
            .unwrap()
            .contains("provide at least 1 argument")
    );
    assert_eq!(
        f.run(&Sender::Player(1), &format!("disarm {tid}"), 2.0)
            .unwrap(),
        "Done! The request affected 1 player!"
    );
    // Unknown targets affect nobody.
    assert_eq!(
        f.run(&Sender::Console, "disarm 99", 3.0).unwrap(),
        "Done! The request affected 0 players!"
    );
}

#[test]
fn a_role_change_ends_admin_custody() {
    let Some(mut f) = fixture() else { return };
    let target = f.human();
    f.run(
        &Sender::Console,
        &format!("disarm {}", f.player_id(target)),
        2.0,
    );
    let _ = f.last_list(1, 2.0);
    f.session.set_role(
        target,
        role::SPECTATOR,
        &f.players,
        &mut f.world,
        &mut f.server,
        5.0,
        &mut rand::thread_rng(),
    );
    assert!(!f.session.is_disarmed(target));
}

#[test]
fn a_player_cannot_undisarm_an_admin_disarmed_target() {
    let Some(mut f) = fixture() else { return };
    // Both players humans of enemy teams so ordinary cuffing would be allowed.
    let a = f.human();
    let b = *f.join_order.iter().find(|&&c| c != a).unwrap();
    f.session.set_role(
        a,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut rand::thread_rng(),
    );
    f.session.set_role(
        b,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut rand::thread_rng(),
    );
    f.run(&Sender::Console, &format!("disarm {}", f.player_id(a)), 3.0);
    let _ = f.last_list(1, 3.0);
    assert!(f.session.is_disarmed(a));
    // The guard sends DisarmMessage(disarm: false) for the admin-disarmed Class-D.
    let a_net = f.players.get(a).unwrap().net_id;
    let mut w = NetworkWriter::new();
    w.write_u32(a_net).write_u8(0);
    assert!(
        f.session
            .on_disarm(b, w.as_bytes(), &f.players, &mut f.server, 4.0)
    );
    // ValidateDisarmament fails for disarmer 0: the custody stays.
    assert!(f.session.is_disarmed(a));
}
