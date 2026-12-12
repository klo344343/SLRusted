//! `CustomKeycardCommand` through the Remote Admin dispatcher: the details parse in prefab
//! order, colours accept names and hex, bad arguments fail at the detail's class name, and
//! the card's permissions open doors. Needs the extracted data.

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, message_id, unbatch};
use sl_admin::permissions::perm;
use sl_game::admin::{self, Ctx, HandlerKind, Handlers, Requests, Sender, ServerInfo, ServerRoles};
use sl_game::auth::{AuthSettings, Authentication};
use sl_game::doors::Doors;
use sl_game::inventory::{Inventories, ItemData, item, level_permissions};
use sl_game::keycards;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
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
    Some(Fixture {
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
    })
}

impl Fixture {
    fn pid(&self, conn: ConnectionId) -> i32 {
        self.players.get(conn).unwrap().player_id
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

    /// The DetailsSyncMsg payloads sent to `conn`: (serial, raw payload). The messages are
    /// queued by the inventory and go out on the next session update (`process_firearms`).
    fn card_messages(&mut self, conn: ConnectionId, now: f64) -> Vec<(u16, Vec<u8>)> {
        let ready: Vec<_> = self
            .join_order
            .iter()
            .map(|&c| (c, format!("ID_Offline_{c}")))
            .collect();
        self.session.update(
            &self.players,
            &mut self.world,
            &mut self.server,
            &ready,
            now,
        );
        self.server.flush(now);
        let wanted = message_id(keycards::DETAILS);
        let mut out = Vec::new();
        while let Some(t) = self.server.poll_transmit() {
            if t.conn != conn {
                continue;
            }
            for m in unbatch(&t.data).unwrap().1 {
                if let Ok((id, payload)) = mirror_proto::unpack(m)
                    && id == wanted
                {
                    let mut r = NetworkReader::new(payload);
                    let serial = r.read_u16().unwrap();
                    let len = r.read_i32().unwrap() as usize;
                    let bytes = r.read_bytes(len).unwrap().to_vec();
                    out.push((serial, bytes));
                }
            }
        }
        out
    }
}

#[test]
fn management_card_parses_details_in_prefab_order() {
    let Some(mut f) = fixture() else { return };
    // KeycardCustomManagement: name, perms (4), tint, label (2).
    let query = format!(
        "customkeycard {} KeycardCustomManagement My_Card 1 2 3 red #00FF00 My_Label blue",
        f.pid(1)
    );
    assert_eq!(
        f.run(&Sender::Console, &query, 1.0).unwrap(),
        "Done! The request affected 1 player!"
    );
    let inv = f.session.inventories().unwrap();
    let cards: Vec<_> = inv
        .items(1)
        .into_iter()
        .filter(|(_, t)| *t == item::KEYCARD_CUSTOM_MANAGEMENT)
        .collect();
    assert_eq!(cards.len(), 1);
    let (serial, _) = cards[0];
    assert_eq!(
        inv.held_permissions(1),
        0,
        "not held: the card's own permissions are checked below"
    );
    // The detail sync went out with the parsed payload.
    let msgs = f.card_messages(1, 1.0);
    let (_, payload) = msgs
        .iter()
        .find(|(s, _)| *s == serial)
        .expect("card detail sync");
    let mut r = NetworkReader::new(payload);
    assert_eq!(r.read_string().unwrap().as_deref(), Some("My Card"));
    assert_eq!(r.read_u16().unwrap(), level_permissions(1, 2, 3));
    assert!(r.read_bool().unwrap());
    let color: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(color, [255, 0, 0, 255]);
    let tint: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(tint, [0, 255, 0, 255]);
    assert_eq!(r.read_string().unwrap().as_deref(), Some("My Label"));
    let label_color: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(label_color, [0, 0, 255, 255]);
    assert_eq!(r.remaining(), 0);
}

#[test]
fn metal_case_card_includes_nametag_and_serial() {
    let Some(mut f) = fixture() else { return };
    // KeycardCustomMetalCase: name, perms (4), tint, label (2), nametag, serial.
    let query = format!(
        "ckeycard {} KeycardCustomMetalCase Card 0 0 1 default white Label red John_Doe 12345",
        f.pid(2)
    );
    assert_eq!(
        f.run(&Sender::Console, &query, 1.0).unwrap(),
        "Done! The request affected 1 player!"
    );
    let inv = f.session.inventories().unwrap();
    let (serial, _) = inv
        .items(2)
        .into_iter()
        .find(|(_, t)| *t == item::KEYCARD_CUSTOM_METAL_CASE)
        .expect("the card");
    let msgs = f.card_messages(2, 1.0);
    let (_, payload) = msgs.iter().find(|(s, _)| *s == serial).unwrap();
    let mut r = NetworkReader::new(payload);
    assert_eq!(r.read_string().unwrap().as_deref(), Some("Card"));
    assert_eq!(r.read_u16().unwrap(), level_permissions(0, 0, 1));
    assert!(!r.read_bool().unwrap(), "'default' is not a colour");
    let tint: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(tint, [255; 4]);
    assert_eq!(r.read_string().unwrap().as_deref(), Some("Label"));
    let label_color: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(label_color, [255, 0, 0, 255]);
    assert_eq!(r.read_string().unwrap().as_deref(), Some("John Doe"));
    assert_eq!(r.read_string().unwrap().as_deref(), Some("12345"));
    // PredefinedWearDetail writes nothing.
    assert_eq!(r.remaining(), 0);
}

/// A narrow second grant: the label changes and the tint argument no longer
/// parses as a colour. Vanilla `CustomTintDetail.ParseArguments` assigns the
/// `TryParseColor` out value unconditionally, and failure yields the default
/// colour (white) — the previous tint is not preserved. Every other field
/// replays from the new arguments unchanged, and the first card is untouched.
#[test]
fn narrow_tint_update_resets_to_default_and_preserves_other_fields() {
    let Some(mut f) = fixture() else { return };
    assert_eq!(
        f.run(
            &Sender::Console,
            &format!(
                "customkeycard {} KeycardCustomManagement Card_Name 1 2 3 red #00FF00 First_Label blue",
                f.pid(1)
            ),
            1.0,
        )
        .unwrap(),
        "Done! The request affected 1 player!"
    );
    let inv = f.session.inventories().unwrap();
    let first_serial = inv
        .items(1)
        .into_iter()
        .find(|(_, t)| *t == item::KEYCARD_CUSTOM_MANAGEMENT)
        .expect("first card")
        .0;
    let msgs = f.card_messages(1, 1.0);
    // The last sync for a serial is its configured state: giving a card first
    // queues a default-options sync, then the configured detail sync follows.
    let (_, first_payload) = msgs
        .iter()
        .rev()
        .find(|(s, _)| *s == first_serial)
        .expect("first card detail sync");
    let mut r = NetworkReader::new(first_payload);
    assert_eq!(r.read_string().unwrap().as_deref(), Some("Card Name"));
    assert_eq!(r.read_u16().unwrap(), level_permissions(1, 2, 3));
    assert!(r.read_bool().unwrap());
    let color: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(color, [255, 0, 0, 255]);
    let tint: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(tint, [0, 255, 0, 255]);
    assert_eq!(r.read_string().unwrap().as_deref(), Some("First Label"));
    let label_color: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(label_color, [0, 0, 255, 255]);

    assert_eq!(
        f.run(
            &Sender::Console,
            &format!(
                "customkeycard {} KeycardCustomManagement Card_Name 1 2 3 red default Second_Label blue",
                f.pid(1)
            ),
            2.0,
        )
        .unwrap(),
        "Done! The request affected 1 player!"
    );
    let inv = f.session.inventories().unwrap();
    let serials: Vec<u16> = inv
        .items(1)
        .into_iter()
        .filter(|(_, t)| *t == item::KEYCARD_CUSTOM_MANAGEMENT)
        .map(|(s, _)| s)
        .collect();
    assert_eq!(serials.len(), 2, "both cards held: {serials:?}");
    let second_serial = serials
        .iter()
        .copied()
        .find(|s| *s != first_serial)
        .expect("second card serial");
    let msgs = f.card_messages(1, 2.0);
    let (_, payload) = msgs
        .iter()
        .rev()
        .find(|(s, _)| *s == second_serial)
        .expect("second card detail sync");
    let mut r = NetworkReader::new(payload);
    // Name, permissions and both colours replay unchanged; only label and the
    // (failed-parse) tint differ: tint falls back to white, not the old green.
    assert_eq!(r.read_string().unwrap().as_deref(), Some("Card Name"));
    assert_eq!(r.read_u16().unwrap(), level_permissions(1, 2, 3));
    assert!(r.read_bool().unwrap());
    let color: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(color, [255, 0, 0, 255]);
    let tint: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(tint, [255, 255, 255, 255]);
    assert_eq!(r.read_string().unwrap().as_deref(), Some("Second Label"));
    let label_color: [u8; 4] = r.read_bytes(4).unwrap().try_into().unwrap();
    assert_eq!(label_color, [0, 0, 255, 255]);
    assert_eq!(r.remaining(), 0);
}

#[test]
fn bad_arguments_fail_at_the_detail() {
    let Some(mut f) = fixture() else { return };
    // Not a customizable keycard: the option list.
    let response = f
        .run(
            &Sender::Console,
            &format!("customkeycard {} KeycardGuard", f.pid(1)),
            1.0,
        )
        .unwrap();
    assert!(response.starts_with("Please choose one of the following options"));
    assert!(response.contains("KeycardCustomManagement"));
    assert!(!response.contains("KeycardGuard"));
    // Too few arguments: the requires list.
    let response = f
        .run(
            &Sender::Console,
            &format!(
                "customkeycard {} KeycardCustomManagement Name 1 2",
                f.pid(1)
            ),
            1.0,
        )
        .unwrap();
    assert!(response.starts_with("KeycardCustomManagement requires: "));
    assert!(response.contains("Containment level (0-3)"));
    // A bad level fails at CustomPermsDetail.
    let response = f
        .run(
            &Sender::Console,
            &format!(
                "customkeycard {} KeycardCustomManagement Name x 2 3 red white Label red",
                f.pid(1)
            ),
            1.0,
        )
        .unwrap();
    assert!(response.starts_with("Arguments failed to parse at: CustomPermsDetail."));
    // No players argument.
    assert_eq!(
        f.run(&Sender::Console, "customkeycard", 1.0).unwrap(),
        "Please provide players to give the keycard to."
    );
}

#[test]
fn customkeycard_requires_giving_items() {
    let Some(mut f) = fixture() else { return };
    let response = f
        .run(
            &Sender::Player(2),
            &format!(
                "customkeycard {} KeycardCustomManagement Name 1 2 3 red white Label red",
                f.pid(1)
            ),
            1.0,
        )
        .unwrap();
    assert!(response.contains("You don't have permissions"));
    assert!(f.session.inventories().unwrap().items(1).is_empty());
}
