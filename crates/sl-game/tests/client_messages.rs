//! The three client messages that used to be logged as unhandled: `VcPrivacyMessage`,
//! `Scp1344StatusMessage` and `NicknameSync.CmdSetNick`. Needs the extracted data for the
//! player prefab (skipped when absent).

mod fixture_guard;

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkWriter, function_hash, message_id, unbatch, unpack};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::nickname::CMD_SET_NICK;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{NickCommand, Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

struct Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
}

impl Fixture {
    fn new(online: bool) -> Option<Self> {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let files = [
            "schema/schema.json",
            "world/identities.json",
            "world/mapgen.json",
            "world/roles.json",
        ];
        let paths: Vec<_> = files.iter().map(|file| data.join(file)).collect();
        if let Some(path) = paths.iter().find(|path| !path.exists()) {
            fixture_guard::missing(path.display());
            return None;
        }
        let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
        let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
        let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
            .unwrap()
            .generate(9_137);
        let role_data: Vec<HumanRoleData> =
            serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let factory =
            PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
        let mut players = Players::new(factory, "client-messages-test".into());
        players.spawn_host(&mut world, &mut server, 0.0).unwrap();
        let spawnpoints = RoleSpawnpoints::new(&role_data, &facility, &mut rand::thread_rng());
        let session = Session::new(
            SessionConfig {
                online_mode: online,
                ..Default::default()
            },
            schema,
            spawnpoints,
            Waypoints::default(),
            None,
            20,
        );
        server.on_connected(1, 0.0);
        players
            .on_add_player(&mut world, &mut server, 1, 0.0)
            .unwrap()
            .unwrap();
        Some(Self {
            session,
            players,
            world,
            server,
        })
    }

    /// `_myNickSync` as it would be sent on the wire.
    fn nickname(&self) -> Vec<u8> {
        let player = self.players.get(1).unwrap();
        self.players
            .factory
            .get(
                self.world.get(player.net_id).unwrap(),
                "NicknameSync",
                "_myNickSync",
            )
            .unwrap()
            .to_vec()
    }

    fn set_nick(&mut self, payload: &[u8]) -> Option<NickCommand> {
        self.session
            .on_set_nick(1, payload, &self.players, &mut self.world)
    }

    fn add_player(&mut self, conn: ConnectionId, now: f64) {
        self.server.on_connected(conn, now);
        self.players
            .on_add_player(&mut self.world, &mut self.server, conn, now)
            .unwrap()
            .unwrap();
        self.session.on_player_added(conn);
    }

    fn visor_statuses(&mut self, now: f64) -> Vec<(ConnectionId, u16, u8)> {
        self.server.flush(now);
        let mut states = Vec::new();
        while let Some(transmit) = self.server.poll_transmit() {
            for packed in unbatch(&transmit.data).unwrap().1 {
                let (id, bytes) = unpack(packed).unwrap();
                if id == message_id(sl_game::session::scp1344::STATUS_MESSAGE) {
                    let [lo, hi, state] = bytes.try_into().unwrap();
                    states.push((transmit.conn, u16::from_le_bytes([lo, hi]), state));
                }
            }
        }
        states
    }
}

fn encoded_string(value: &str) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_string(Some(value));
    w.into_bytes()
}

fn null_string() -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_string(None);
    w.into_bytes()
}

fn scp1344(serial: u16, state: u8) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial).write_u8(state);
    w.into_bytes()
}

#[test]
fn scp1344_detects_enemies_in_range_and_clears_after_movement_or_role_change() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    f.session.on_player_added(1);
    f.add_player(2, 0.0);
    for (conn, role) in [(1, role::CLASS_D), (2, role::SCIENTIST)] {
        f.session.set_role(
            conn,
            role,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.0,
            &mut rand::thread_rng(),
        );
    }
    assert!(f.session.teleport(1, [0.0, 0.0, 0.0], &mut f.server, 0.0));
    assert!(f.session.teleport(2, [10.0, 0.0, 0.0], &mut f.server, 0.0));
    assert!(
        f.session
            .enable_effect(1, "Scp1344", 0.0, &f.players, &mut f.world)
    );
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.0);
    assert_eq!(f.session.effect_intensity(2, "Scp1344Detected"), 0);
    // The first Update samples movement; the next Update consumes that state.
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.01);
    assert_eq!(f.session.effect_intensity(2, "Scp1344Detected"), 1);
    assert_eq!(f.session.effect_intensity(1, "Scp1344Detected"), 0);
    assert!(f.session.teleport(2, [40.0, 0.0, 0.0], &mut f.server, 1.02));
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 2.0);
    assert_eq!(f.session.effect_intensity(2, "Scp1344Detected"), 0);
    assert!(f.session.teleport(2, [10.0, 0.0, 0.0], &mut f.server, 2.0));
    f.session.set_role(
        2,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut rand::thread_rng(),
    );
    assert!(f.session.teleport(2, [10.0, 0.0, 0.0], &mut f.server, 2.0));
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 3.0);
    assert_eq!(f.session.effect_intensity(2, "Scp1344Detected"), 0);
}

/// The mark is recomputed from the live observer set every tick: when the only
/// visor wearer disconnects, the target's `Scp1344Detected` must clear on the
/// next update and stay cleared.
#[test]
fn scp1344_detected_clears_when_the_last_observer_disconnects() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    f.session.on_player_added(1);
    f.add_player(2, 0.0);
    for (conn, role) in [(1, role::CLASS_D), (2, role::SCIENTIST)] {
        f.session.set_role(
            conn,
            role,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.0,
            &mut rand::thread_rng(),
        );
    }
    assert!(f.session.teleport(1, [0.0, 0.0, 0.0], &mut f.server, 0.0));
    assert!(f.session.teleport(2, [10.0, 0.0, 0.0], &mut f.server, 0.0));
    assert!(
        f.session
            .enable_effect(1, "Scp1344", 0.0, &f.players, &mut f.world)
    );
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.0);
    assert_eq!(f.session.effect_intensity(2, "Scp1344Detected"), 0);
    // The first Update samples movement; the next Update consumes that state.
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 1.01);
    assert_eq!(f.session.effect_intensity(2, "Scp1344Detected"), 1);

    let observer_net_id = f.players.get(1).unwrap().net_id;
    f.session.on_disconnected(1, Some(observer_net_id));
    f.players
        .on_disconnected(&mut f.world, &mut f.server, 1, 1.5);
    f.server.on_disconnected(1);

    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 2.0);
    assert_eq!(
        f.session.effect_intensity(2, "Scp1344Detected"),
        0,
        "the last observer leaving must remove the mark"
    );
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 3.0);
    assert_eq!(f.session.effect_intensity(2, "Scp1344Detected"), 0);
}

#[test]
fn the_message_ids_and_the_command_hash_match_the_1429_schema() {
    assert_eq!(
        message_id("VoiceChat.VoiceChatPrivacySettings+VcPrivacyMessage"),
        3611
    );
    assert_eq!(
        message_id("InventorySystem.Items.Usables.Scp1344.Scp1344StatusMessage"),
        42458
    );
    assert_eq!(function_hash(CMD_SET_NICK), 38921);
}

#[test]
fn voice_chat_privacy_flags_are_kept_per_connection() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    assert_eq!(f.session.vc_privacy_flags(1), None);
    // SettingsSelected | AllowMicCapture.
    assert!(f.session.on_vc_privacy(1, &[1 | 2], &f.players));
    assert_eq!(f.session.vc_privacy_flags(1), Some(3));
    // A later message replaces the flags, it does not merge them.
    assert!(f.session.on_vc_privacy(1, &[1 | 2 | 4], &f.players));
    assert_eq!(f.session.vc_privacy_flags(1), Some(7));
    // A payload without the flags byte does not deserialize.
    assert!(!f.session.on_vc_privacy(1, &[], &f.players));
    assert_eq!(f.session.vc_privacy_flags(1), Some(7));
    // A connection without a player is ignored, like `ReferenceHub.TryGetHub`.
    assert!(f.session.on_vc_privacy(9, &[7], &f.players));
    assert_eq!(f.session.vc_privacy_flags(9), None);
}

#[test]
fn scp1344_status_messages_are_accepted_and_short_ones_are_not() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    // `Inventory.OnLocalClientStarted`: the join-time Idle with serial 0.
    assert!(
        f.session
            .on_scp1344_status(1, &scp1344(0, 0), &f.players, &mut f.server, 0.0)
    );
    // A worn item reporting its state, and an inspect request.
    assert!(
        f.session
            .on_scp1344_status(1, &scp1344(5, 4), &f.players, &mut f.server, 0.0)
    );
    assert!(
        f.session
            .on_scp1344_status(1, &scp1344(0, 8), &f.players, &mut f.server, 0.0)
    );
    // A truncated message would throw in Mirror.
    let short = scp1344(0, 0);
    assert!(
        !f.session
            .on_scp1344_status(1, &short[..2], &f.players, &mut f.server, 0.0)
    );
    assert!(
        !f.session
            .on_scp1344_status(1, &[], &f.players, &mut f.server, 0.0)
    );
}

#[test]
fn scp1344_applies_wearable_status_and_allows_canceling_removal() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let item_path = data.join("world/items.json");
    if !item_path.exists() {
        fixture_guard::missing(item_path.display());
        return;
    }
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let schema = sl_proto::Schema::load(&data.join("schema/schema.json")).unwrap();
    let templates =
        sl_proto::Templates::load(&schema, &data.join("world/identities.json")).unwrap();
    let pickup = templates
        .prefabs
        .values()
        .find(|prefab| prefab.object == "SCP1344Pickup")
        .unwrap();
    f.session.set_inventories(Inventories::new(
        ItemData::parse(&std::fs::read_to_string(item_path).unwrap()).unwrap(),
    ));
    f.session
        .add_pickup_template(item::SCP1344, pickup.clone(), Some(0.4));
    f.session.on_player_added(1);
    f.session.force_start(&mut f.world, 0.0);
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        &mut rand::thread_rng(),
    );
    let inv = f.session.inventories_mut().unwrap();
    let serial = inv
        .give(
            1,
            item::SCP1344,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            1.0,
        )
        .unwrap();
    assert_eq!(
        inv.select_serial(1, serial, &f.players, &mut f.world),
        Some((serial, item::SCP1344))
    );
    let step = |f: &mut Fixture, now| {
        f.session.update(
            &f.players,
            &mut f.world,
            &mut f.server,
            &[(1, "client".to_owned())],
            now,
        );
    };
    let effect = |f: &Fixture, script: &str| {
        let handle = f.players.get(1).unwrap();
        let component = f
            .players
            .factory
            .component_index("PlayerEffectsController")
            .unwrap();
        let effects = &f.world.get(handle.net_id).unwrap().components[usize::from(component)]
            .state()
            .lists[0];
        effects.items()[f.players.factory.effect_index(script).unwrap()][0]
    };
    let started = [0, serial.to_le_bytes()[0], serial.to_le_bytes()[1]];
    assert!(f.session.on_usable(1, &started, &mut f.server, 1.1));
    for at in [1.1, 2.5, 7.6, 7.7] {
        step(&mut f, at);
    }
    assert_eq!(effect(&f, "CustomPlayerEffects.Scp1344"), 1);
    assert_eq!(effect(&f, "CustomPlayerEffects.Blindness"), 100);
    assert_eq!(
        f.visor_statuses(7.7),
        [1, 2, 3, 4].map(|state| (1, serial, state))
    );
    step(&mut f, 8.5);
    assert_eq!(f.session.inventories().unwrap().current(1), None);
    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .select_serial(1, serial, &f.players, &mut f.world)
            .is_none()
    );

    // The local inventory requests a snapshot with Idle and serial 0.
    const IDLE: u8 = 0;
    const ACTIVE: u8 = 4;
    let request_snapshot = |f: &mut Fixture, now| {
        assert!(
            f.session
                .on_scp1344_status(2, &scp1344(0, IDLE), &f.players, &mut f.server, now,)
        );
        f.visor_statuses(now)
    };
    f.add_player(2, 8.51);
    assert_eq!(request_snapshot(&mut f, 8.52), [(2, serial, ACTIVE)]);
    assert!(request_snapshot(&mut f, 8.53).is_empty());

    let observer = f.players.get(2).unwrap();
    f.session.on_disconnected(2, Some(observer.net_id));
    f.players
        .on_disconnected(&mut f.world, &mut f.server, 2, 8.54);
    f.server.on_disconnected(2);
    f.add_player(2, 8.55);
    assert_eq!(request_snapshot(&mut f, 8.56), [(2, serial, ACTIVE)]);

    let [lo, hi] = serial.to_le_bytes();
    assert!(f.session.on_drop(
        1,
        &[lo, hi, 0],
        &f.players,
        &mut f.world,
        &mut f.server,
        8.6
    ));
    assert_eq!(effect(&f, "CustomPlayerEffects.Blindness"), 101);
    assert!(f.session.on_usable(1, &started, &mut f.server, 8.7));
    step(&mut f, 9.3);
    assert_eq!(effect(&f, "CustomPlayerEffects.Scp1344"), 1);
    assert_eq!(f.session.inventories().unwrap().current(1), None);
    assert!(f.session.on_drop(
        1,
        &[lo, hi, 0],
        &f.players,
        &mut f.world,
        &mut f.server,
        9.4
    ));
    step(&mut f, 14.6);
    assert_eq!(effect(&f, "CustomPlayerEffects.Scp1344"), 0);
    assert_eq!(effect(&f, "CustomPlayerEffects.SeveredEyes"), 1);
    assert_eq!(effect(&f, "CustomPlayerEffects.Blindness"), 101);
    assert!(
        f.world
            .objects()
            .any(|(_, object)| object.asset_id == pickup.asset_id)
    );
}

#[test]
fn the_first_nickname_command_sanitizes_and_the_next_ones_are_ignored() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let before = f.nickname();
    assert_eq!(
        f.set_nick(&encoded_string("[SL] <b>Paw</b>")),
        Some(NickCommand::Applied)
    );
    assert_eq!(
        f.nickname(),
        encoded_string("(SL) ＜b＞Paw＜/b＞"),
        "CleanNickName, SanitizeRichText and the square bracket replacement"
    );
    assert_eq!(f.session.nickname(1), Some("(SL) ＜b＞Paw＜/b＞"));
    // `NickSet` is now true: the command does nothing at all.
    assert_eq!(
        f.set_nick(&encoded_string("Other")),
        Some(NickCommand::Ignored)
    );
    assert_eq!(f.nickname(), encoded_string("(SL) ＜b＞Paw＜/b＞"));
    assert_ne!(before, f.nickname());
}

#[test]
fn nickname_command_fallbacks_match_the_original() {
    // Null, empty and overlong names: the game bans or kicks; the nickname is a placeholder.
    for (payload, expected) in [
        (null_string(), "(null)"),
        (encoded_string(" \u{200B} "), "Empty Name"),
        (encoded_string(&"y".repeat(1025)), "(too long)"),
    ] {
        let Some(mut f) = Fixture::new(false) else {
            return;
        };
        let empty = expected == "Empty Name";
        assert_eq!(
            f.set_nick(&payload),
            Some(if empty {
                NickCommand::Empty
            } else {
                NickCommand::Applied
            })
        );
        assert_eq!(f.nickname(), encoded_string(expected));
        assert_eq!(f.session.nickname(1), Some(expected));
    }
}

#[test]
fn a_nickname_command_that_does_not_deserialize_disconnects() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let before = f.nickname();
    // Length 5 with one byte behind it.
    assert_eq!(f.set_nick(&[5, 0, b'a']), None);
    assert_eq!(f.nickname(), before);
    assert_eq!(f.session.nickname(1), None);
}

#[test]
fn online_mode_ignores_the_nickname_command() {
    let Some(mut f) = Fixture::new(true) else {
        return;
    };
    let before = f.nickname();
    assert_eq!(
        f.set_nick(&encoded_string("Pawmii")),
        Some(NickCommand::Ignored)
    );
    assert_eq!(f.nickname(), before);
    assert_eq!(f.session.nickname(1), None);
}
