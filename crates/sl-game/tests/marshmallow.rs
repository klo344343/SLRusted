//! Marshmallow Man's server attack against the extracted prefab: the credited swing damages
//! a target inside the small sphere, sends the swing/hit RPCs and a direct hitmarker.

use std::{path::Path, sync::Arc};

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::{Attacker, DamageHandler, HITMARKER, Kind, Ragdolls, translation};
use sl_game::doors::permission;
use sl_game::firearms::AUTOSYNC_MESSAGE;
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::marshmallow::{interaction, msg};
use sl_game::motor::state;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::seasonal::holiday;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::{RelativePosition, Waypoints};
use sl_mapgen::Facility;
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};

const MARSHMALLOW_EFFECT_SCRIPT: &str = "InventorySystem.Items.MarshmallowMan.MarshmallowEffect";

struct Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
}

fn fixture(victim_role: i8) -> Option<Fixture> {
    fixture_with_holiday(victim_role, holiday::NONE)
}

fn fixture_with_holiday(victim_role: i8, active_holiday: i32) -> Option<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let [schema, identities, items, roles] = [
        "schema/schema.json",
        "world/identities.json",
        "world/items.json",
        "world/roles.json",
    ]
    .map(|p| root.join(p));
    if [&schema, &identities, &items, &roles]
        .iter()
        .any(|p| !p.exists())
    {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema).unwrap());
    let templates = sl_proto::Templates::load(&schema, &identities).unwrap();
    let items = ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap();
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(roles).unwrap()).unwrap();
    let factory = PlayerFactory::new(
        schema.clone(),
        &templates,
        PlayerConfig::default(),
        active_holiday,
    )
    .unwrap();
    let mut session = Session::new(
        SessionConfig {
            active_holiday,
            ..SessionConfig::default()
        },
        schema,
        RoleSpawnpoints::new(&roles, &Facility::default(), &mut rand::thread_rng()),
        Waypoints::from_net_ids(vec![(100, [0.0; 3])]),
        None,
        20,
    );
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    session.set_inventories(Inventories::new(items));
    let mut players = Players::new(factory, "salt".into());
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap();
        session.on_player_added(conn);
    }
    session.force_start(&mut world, 0.0);
    let mut rng = rand::thread_rng();
    for conn in [1, 2] {
        session.set_role(
            conn,
            if conn == 1 {
                role::CLASS_D
            } else {
                victim_role
            },
            &players,
            &mut world,
            &mut server,
            0.1,
            &mut rng,
        );
    }
    assert!(session.teleport(1, [0.0, 0.0, 0.0], &mut server, 0.2));
    assert!(session.teleport(2, [0.0, 0.0, 1.2], &mut server, 0.2));
    step(&mut session, &players, &mut world, &mut server, 0.3);
    Some(Fixture {
        session,
        players,
        world,
        server,
    })
}

fn step(
    session: &mut Session,
    players: &Players,
    world: &mut World,
    server: &mut MirrorServer,
    now: f64,
) {
    session.update_with_simulation(players, world, server, &[], now, now, 0.05);
}

fn autosync(serial: u16, item_type: i32, data: &[u8]) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    sl_game::firearms::write_autosync(&mut w, serial, item_type, data);
    w.into_bytes()
}

fn swing_with_target(target_id: Option<i32>) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    // `MarshmallowItem.ServerProcessCmd` has no command byte: any non-empty payload is a swing.
    RelativePosition::NONE.write(&mut w);
    for v in [0.0f32, 0.0, 0.0, 1.0] {
        w.write_f32(v);
    }
    if let Some(id) = target_id {
        write_player_id(&mut w, id);
        RelativePosition::NONE.write(&mut w);
    }
    w.into_bytes()
}

fn swing() -> Vec<u8> {
    swing_with_target(None)
}

fn received(server: &mut MirrorServer, now: f64) -> Vec<(sl_net::ConnectionId, Vec<u8>)> {
    server.broadcast(now, |_| vec![]);
    let mut out = Vec::new();
    while let Some(t) = server.poll_transmit() {
        out.extend(
            unbatch(&t.data)
                .unwrap()
                .1
                .into_iter()
                .map(|m| (t.conn, m.to_vec())),
        );
    }
    out
}

/// The payloads of the marshmallow's `AutosyncMessage`s and their receivers.
fn rpc_payloads(
    messages: &[(sl_net::ConnectionId, Vec<u8>)],
    serial: u16,
) -> Vec<(sl_net::ConnectionId, Vec<u8>)> {
    messages
        .iter()
        .filter_map(|(conn, message)| {
            let (id, body) = unpack(message).ok()?;
            if id != message_id(AUTOSYNC_MESSAGE) {
                return None;
            }
            let (found, item_type, data) = sl_game::firearms::read_autosync(body).ok()?;
            (found == serial && item_type == item::MARSHMALLOW).then_some((*conn, data))
        })
        .collect()
}

fn give_marshmallow(f: &mut Fixture) -> u16 {
    give_marshmallow_to(f, 1, 0.4)
}

fn give_marshmallow_unselected(f: &mut Fixture) -> u16 {
    f.session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::MARSHMALLOW,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.4,
        )
        .unwrap()
}

fn select_payload(serial: u16) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial);
    w.into_bytes()
}

fn drop_payload(serial: u16) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial).write_bool(false);
    w.into_bytes()
}

fn give_marshmallow_to(f: &mut Fixture, conn: sl_net::ConnectionId, now: f64) -> u16 {
    let serial = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            conn,
            item::MARSHMALLOW,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            now,
        )
        .unwrap();
    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .select_serial(conn, serial, &f.players, &mut f.world)
            .is_some()
    );
    serial
}

fn mark_evil(f: &mut Fixture, serial: u16) {
    f.session
        .inventories_mut()
        .unwrap()
        .marshmallows
        .mark_evil(serial);
}

fn cackle(f: &mut Fixture, serial: u16, now: f64) -> bool {
    f.session
        .on_autosync(1, &autosync(serial, item::MARSHMALLOW, &[]), now)
}

fn cackle_payloads(messages: &[(sl_net::ConnectionId, Vec<u8>)], serial: u16) -> Vec<Vec<u8>> {
    rpc_payloads(messages, serial)
        .into_iter()
        .filter_map(|(_, data)| (data.first() == Some(&4)).then_some(data))
        .collect()
}

fn set_marshmallow_effect(
    f: &mut Fixture,
    conn: sl_net::ConnectionId,
    intensity: u8,
    duration: f32,
    now: f64,
) -> bool {
    f.session.set_effect_state_for_test(
        conn,
        MARSHMALLOW_EFFECT_SCRIPT,
        intensity,
        duration,
        now,
        &f.players,
        &mut f.world,
    )
}

fn marshmallow_effect_intensity(f: &Fixture, conn: sl_net::ConnectionId) -> u8 {
    f.session
        .effect_intensity_for_test(conn, MARSHMALLOW_EFFECT_SCRIPT)
}

fn holster_payloads(messages: &[(sl_net::ConnectionId, Vec<u8>)], serial: u16) -> Vec<Vec<u8>> {
    rpc_payloads(messages, serial)
        .into_iter()
        .map(|(_, data)| data)
        .filter(|data| data == &vec![msg::HOLSTER])
        .collect()
}

fn sprint_request() -> Vec<u8> {
    let mut w = NetworkWriter::new();
    SyncData {
        movement_state: state::SPRINTING,
        position: None,
        rotation: None,
        custom: false,
    }
    .write(&mut w);
    w.into_bytes()
}

#[test]
fn marshmallow_without_a_claimed_target_spares_players() {
    let Some(mut f) = fixture(role::SCIENTIST) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    let before = f.session.health(2).unwrap().health;
    assert!(
        f.session
            .on_autosync(1, &autosync(serial, item::MARSHMALLOW, &swing()), 0.5)
    );
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert_eq!(
        f.session.health(2).unwrap().health,
        before,
        "`ServerAttack` only damages the `ReferenceHub` claimed by the client"
    );
}

#[test]
fn marshmallow_swing_damages_enemy_and_reports_the_hit() {
    let Some(mut f) = fixture(role::SCIENTIST) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    let Some(victim_id) = f.players.get(2).map(|hub| hub.player_id) else {
        return;
    };
    let before = f.session.health(2).unwrap().health;
    assert!(f.session.on_autosync(
        1,
        &autosync(
            serial,
            item::MARSHMALLOW,
            &swing_with_target(Some(victim_id))
        ),
        0.5
    ));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    let after = f.session.health(2).unwrap().health;
    assert!(
        after < before,
        "the swing must damage the victim: {before} -> {after}"
    );
    let messages = received(&mut f.server, 0.7);
    assert!(
        messages
            .iter()
            .any(|(c, m)| *c == 1 && unpack(m).unwrap().0 == message_id(HITMARKER)),
        "the owner gets a direct hitmarker"
    );
    let rpcs = rpc_payloads(&messages, serial);
    assert!(
        rpcs.iter().any(|(_, data)| data.first() == Some(&1)),
        "the hit RPC must be public"
    );
    assert!(
        rpcs.iter()
            .any(|(conn, data)| *conn == 2 && data.first() == Some(&0)),
        "the swing RPC goes to everyone but the owner"
    );
}

#[test]
fn marshmallow_with_a_claimed_target_spares_everybody_else() {
    let Some(mut f) = fixture(role::SCIENTIST) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    let Some(owner_id) = f.players.get(1).map(|hub| hub.player_id) else {
        return;
    };
    let before = f.session.health(2).unwrap().health;
    assert!(f.session.on_autosync(
        1,
        &autosync(
            serial,
            item::MARSHMALLOW,
            &swing_with_target(Some(owner_id))
        ),
        0.5
    ));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert_eq!(
        f.session.health(2).unwrap().health,
        before,
        "the server must not retarget a swing to a player the client did not claim"
    );
}

#[test]
fn marshmallow_spares_same_team_without_the_effect_but_hits_a_disguised_player() {
    // The disguise is a Christmas/Halloween effect, so the factory must expose it.
    let Some(mut f) = fixture_with_holiday(role::CLASS_D, holiday::CHRISTMAS) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    let Some(victim_id) = f.players.get(2).map(|hub| hub.player_id) else {
        return;
    };
    let before = f.session.health(2).unwrap().health;
    assert!(f.session.on_autosync(
        1,
        &autosync(
            serial,
            item::MARSHMALLOW,
            &swing_with_target(Some(victim_id))
        ),
        0.5
    ));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert_eq!(f.session.health(2).unwrap().health, before);

    assert!(
        f.session
            .enable_effect(2, "MarshmallowEffect", 5.0, &f.players, &mut f.world,)
    );
    assert!(f.session.on_autosync(
        1,
        &autosync(
            serial,
            item::MARSHMALLOW,
            &swing_with_target(Some(victim_id))
        ),
        1.5
    ));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 1.6);
    assert!(
        f.session.health(2).unwrap().health < before,
        "a player wearing the disguise is damageable"
    );
}

fn marshmallow_kill(f: &Fixture) -> DamageHandler {
    let owner = f.players.get(1).expect("owner");
    DamageHandler {
        attacker: Some(Attacker {
            net_id: owner.net_id,
            player_id: owner.player_id,
            nickname: "owner".to_owned(),
            role: role::CLASS_D,
            unit_name_id: 0,
        }),
        damage: 90.0,
        kind: Kind::Marshmallow,
    }
}

#[test]
fn marshmallow_death_of_an_scp_queues_the_termination_announcement() {
    let Some(mut f) = fixture(role::SCP_173) else {
        return;
    };
    let handler = marshmallow_kill(&f);
    assert!(
        f.session
            .kill(2, &handler, &f.players, &mut f.world, &mut f.server, 0.7)
    );
    assert_eq!(
        f.session.cassie_pending(),
        1,
        "`CassieScpTerminationAnnouncement.AnnounceScpTermination` queues a line for SCP deaths"
    );
}

#[test]
fn marshmallow_death_of_a_human_does_not_queue_a_termination_announcement() {
    let Some(mut f) = fixture(role::SCIENTIST) else {
        return;
    };
    let handler = marshmallow_kill(&f);
    assert!(
        f.session
            .kill(2, &handler, &f.players, &mut f.world, &mut f.server, 0.7)
    );
    assert_eq!(f.session.cassie_pending(), 0);
}

#[test]
fn scp_death_from_universal_damage_and_warhead_queues_termination() {
    for handler in [
        DamageHandler::universal(1000.0, translation::FALLDOWN),
        DamageHandler {
            attacker: None,
            damage: 1000.0,
            kind: Kind::Warhead,
        },
    ] {
        let Some(mut f) = fixture(role::SCP_173) else {
            assert_ne!(
                std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
                Ok("1"),
                "missing extracted fixtures"
            );
            return;
        };
        assert!(
            f.session
                .kill(2, &handler, &f.players, &mut f.world, &mut f.server, 0.7)
        );
        assert_eq!(f.session.cassie_pending(), 1, "handler: {handler:?}");
    }
}

#[test]
fn scp_killed_by_class_d_explosion_queues_termination() {
    let Some(mut f) = fixture(role::SCP_173) else {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing extracted fixtures"
        );
        return;
    };
    let mut handler = marshmallow_kill(&f);
    handler.kind = Kind::Explosion {
        force: [0.0; 3],
        explosion_type: 0,
    };
    assert!(
        f.session
            .kill(2, &handler, &f.players, &mut f.world, &mut f.server, 0.7)
    );
    assert_eq!(f.session.cassie_pending(), 1);
}

#[test]
fn scp_killed_by_foundation_explosion_queues_unit_termination() {
    let Some(mut f) = fixture(role::SCP_173) else {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing extracted fixtures"
        );
        return;
    };
    let mut handler = marshmallow_kill(&f);
    handler.kind = Kind::Explosion {
        force: [0.0; 3],
        explosion_type: 0,
    };
    handler.attacker.as_mut().unwrap().role = role::NTF_PRIVATE;
    assert!(
        f.session
            .kill(2, &handler, &f.players, &mut f.world, &mut f.server, 0.7)
    );
    assert_eq!(f.session.cassie_pending(), 1);
}

#[test]
fn scp_killed_by_scp_or_unset_explosion_attacker_queues_termination() {
    for role in [Some(role::SCP_939), None] {
        let Some(mut f) = fixture(role::SCP_173) else {
            assert_ne!(
                std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
                Ok("1"),
                "missing extracted fixtures"
            );
            return;
        };
        let mut handler = marshmallow_kill(&f);
        handler.kind = Kind::Explosion {
            force: [0.0; 3],
            explosion_type: 0,
        };
        if let Some(role) = role {
            handler.attacker.as_mut().unwrap().role = role;
        } else {
            handler.attacker = None;
        }
        assert!(
            f.session
                .kill(2, &handler, &f.players, &mut f.world, &mut f.server, 0.7)
        );
        assert_eq!(f.session.cassie_pending(), 1);
    }
}

#[test]
fn evil_marshmallow_kill_adds_one_hundred_ahp_to_the_owner() {
    let Some(mut f) = fixture(role::SCIENTIST) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    mark_evil(&mut f, serial);

    // `Scp021J.OnEffectsActivated` leaves one persistent 450/450 process on the owner.
    assert!(f.session.grant_evil_ahp_for_test(1));
    assert_eq!(f.session.health(1).unwrap().ahp.value(), 450.0);
    // The victim must actually die for `ServerAttack` to grant the AHP; 90 damage kills a
    // 10 HP scientist regardless of friendly-fire rules.
    assert!(
        f.session
            .set_health(2, 10.0, &f.players, &mut f.server, 1.4)
    );

    // `ServerAttack`: the victim is dead, the owner is evil and `EvilAHPProcess.CurrentAmount`
    // is incremented by `EvilAHPOnKill`, with no clamp.
    let Some(victim_id) = f.players.get(2).map(|hub| hub.player_id) else {
        return;
    };
    assert!(f.session.on_autosync(
        1,
        &autosync(
            serial,
            item::MARSHMALLOW,
            &swing_with_target(Some(victim_id))
        ),
        1.5
    ));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 1.6);
    assert!(
        f.session.health(2).is_none() || f.session.health(2).unwrap().health <= 0.0,
        "the victim must die from the 90 damage marshmallow hit"
    );
    assert_eq!(
        f.session.ahp_process_amount_for_test(1),
        Some(550.0),
        "`EvilAHPProcess.CurrentAmount += EvilAHPOnKill` is direct and not clamped"
    );
}

#[test]
fn evil_marshmallow_regenerates_three_health_per_second() {
    let Some(mut f) = fixture(role::CLASS_D) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    assert!(
        f.session
            .set_health(1, 70.0, &f.players, &mut f.server, 0.4)
    );
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.5);
    assert_eq!(
        f.session.health(1).unwrap().health,
        70.0,
        "a normal marshmallow does not heal its owner"
    );

    mark_evil(&mut f, serial);
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.7);
    let after = f.session.health(1).unwrap().health;
    assert!(
        (after - 70.15).abs() < 1e-4,
        "`AlwaysUpdate` heals 3 HP/s while the evil marshmallow is held: {after}"
    );
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 1.1);
    let after = f.session.health(1).unwrap().health;
    assert!(
        (after - 70.3).abs() < 1e-4,
        "the heal is proportional to the simulation delta: {after}"
    );
}

#[test]
fn marshmallow_cackle_requires_evil_mode_and_waits_seven_seconds() {
    let Some(mut f) = fixture(role::CLASS_D) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    assert!(cackle(&mut f, serial, 0.5));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert!(
        cackle_payloads(&received(&mut f.server, 0.7), serial).is_empty(),
        "a non-evil marshmallow cannot cackle"
    );

    mark_evil(&mut f, serial);
    assert!(cackle(&mut f, serial, 1.0));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 1.1);
    let messages = received(&mut f.server, 1.2);
    let payloads = cackle_payloads(&messages, serial);
    assert!(!payloads.is_empty(), "the cackle RPC must be public");
    let payload = &payloads[0];
    let mut r = NetworkReader::new(&payload[1..]);
    assert_eq!(
        r.read_f64().expect("NextUse"),
        8.0,
        "NextUse = now + 7 seconds"
    );
    assert_eq!(r.read_f64().expect("InitialTime"), 1.0, "InitialTime = now");
    assert!(
        r.read_f64().is_err(),
        "only the two cooldown doubles follow"
    );

    assert!(cackle(&mut f, serial, 1.3));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 1.4);
    assert!(
        cackle_payloads(&received(&mut f.server, 1.5), serial).is_empty(),
        "a second cackle inside seven seconds is ignored"
    );

    assert!(cackle(&mut f, serial, 8.01));
    step(
        &mut f.session,
        &f.players,
        &mut f.world,
        &mut f.server,
        8.11,
    );
    assert!(
        !cackle_payloads(&received(&mut f.server, 8.21), serial).is_empty(),
        "the cackle is ready again after seven seconds"
    );
}

#[test]
fn marshmallow_cackle_traumatizes_players_within_five_meters_on_halloween() {
    let Some(mut f) = fixture_with_holiday(role::CLASS_D, holiday::HALLOWEEN) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    mark_evil(&mut f, serial);
    assert_eq!(f.session.effect_intensity(2, "TraumatizedByEvil"), 0);
    assert!(cackle(&mut f, serial, 0.5));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert_eq!(
        f.session.effect_intensity(2, "TraumatizedByEvil"),
        1,
        "`EnableEffect<TraumatizedByEvil>(5f)` reaches nearby players"
    );
    // Five seconds from the cackle (enabled at 0.6 s) the effect expires.
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 5.5);
    assert_eq!(f.session.effect_intensity(2, "TraumatizedByEvil"), 1);
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 5.7);
    assert_eq!(f.session.effect_intensity(2, "TraumatizedByEvil"), 0);
}

#[test]
fn marshmallow_cackle_spares_a_player_holding_an_evil_marshmallow() {
    let Some(mut f) = fixture_with_holiday(role::CLASS_D, holiday::HALLOWEEN) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    mark_evil(&mut f, serial);
    let victim_serial = give_marshmallow_to(&mut f, 2, 0.45);
    mark_evil(&mut f, victim_serial);
    assert!(cackle(&mut f, serial, 0.5));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert_eq!(
        f.session.effect_intensity(2, "TraumatizedByEvil"),
        0,
        "a player holding an evil marshmallow is not traumatized"
    );
}

#[test]
fn marshmallow_cackle_only_reaches_players_within_five_meters() {
    let Some(mut f) = fixture_with_holiday(role::CLASS_D, holiday::HALLOWEEN) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    mark_evil(&mut f, serial);
    assert!(f.session.teleport(2, [0.0, 0.0, 5.1], &mut f.server, 0.45));
    assert!(cackle(&mut f, serial, 0.5));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert_eq!(
        f.session.effect_intensity(2, "TraumatizedByEvil"),
        0,
        "the cackle radius is five metres"
    );
    assert!(f.session.teleport(2, [0.0, 0.0, 4.9], &mut f.server, 7.5));
    assert!(cackle(&mut f, serial, 7.51));
    step(
        &mut f.session,
        &f.players,
        &mut f.world,
        &mut f.server,
        7.61,
    );
    assert_eq!(
        f.session.effect_intensity(2, "TraumatizedByEvil"),
        1,
        "a nearby player without an evil marshmallow is traumatized"
    );
}

#[test]
fn evil_marshmallow_grants_scp_override_door_permissions() {
    let Some(mut f) = fixture(role::CLASS_D) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    assert_eq!(
        f.session.door_permissions(1) & permission::SCP_OVERRIDE,
        0,
        "a normal marshmallow is not a door permission provider"
    );
    mark_evil(&mut f, serial);
    assert_ne!(
        f.session.door_permissions(1) & permission::SCP_OVERRIDE,
        0,
        "`MarshmallowItem.GetPermissions` grants ScpOverride in evil mode"
    );
}

#[test]
fn marshmallow_holster_request_sends_public_rpc_two() {
    let Some(mut f) = fixture(role::CLASS_D) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    received(&mut f.server, 0.4);
    assert!(f.session.request_marshmallow_holster(1));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    let payloads: Vec<Vec<u8>> = rpc_payloads(&received(&mut f.server, 0.7), serial)
        .into_iter()
        .map(|(_, data)| data)
        .collect();
    assert_eq!(
        payloads.len(),
        2,
        "a public RPC reaches every connected client"
    );
    assert!(
        payloads.iter().all(|data| data == &vec![msg::HOLSTER]),
        "`ServerRequestHolster` sends RpcType.Holster with no arguments"
    );
}

#[test]
fn marshmallow_is_selected_on_add_and_reselected_every_frame() {
    let Some(mut f) = fixture(role::CLASS_D) else {
        return;
    };
    let other = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::ADRENALINE,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.4,
        )
        .unwrap();
    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .select_serial(1, other, &f.players, &mut f.world)
            .is_some()
    );
    let serial = give_marshmallow_unselected(&mut f);
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.5);
    assert_eq!(
        f.session.inventories_mut().unwrap().current(1),
        Some((serial, item::MARSHMALLOW)),
        "`MarshmallowItem.OnAdded` calls `ServerSelectItem(ItemSerial)`"
    );

    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .force_select_for_test(1, other, &f.players, &mut f.world)
            .is_some()
    );
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert_eq!(
        f.session.inventories_mut().unwrap().current(1),
        Some((serial, item::MARSHMALLOW)),
        "`MarshmallowItem.AlwaysUpdate` reselects the item every frame"
    );
}

#[test]
fn equipped_marshmallow_cannot_be_dropped_by_a_client() {
    let Some(mut f) = fixture(role::CLASS_D) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    assert!(
        !f.session.inventories_mut().unwrap().allow_dropping(serial),
        "`ItemBase.AllowDropping` is false while an `AllowHolster = false` item is equipped"
    );
    assert!(f.session.on_drop(
        1,
        &drop_payload(serial),
        &f.players,
        &mut f.world,
        &mut f.server,
        0.5
    ));
    assert_eq!(
        f.session.inventories_mut().unwrap().current(1),
        Some((serial, item::MARSHMALLOW)),
        "`ItemBase.AllowDropping` is false for an equipped item with `AllowHolster = false`"
    );
}

#[test]
fn marshmallow_blocks_client_item_selection() {
    let Some(mut f) = fixture(role::CLASS_D) else {
        return;
    };
    let other = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::ADRENALINE,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.4,
        )
        .unwrap();
    let serial = give_marshmallow_unselected(&mut f);
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.5);
    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .force_select_for_test(1, other, &f.players, &mut f.world)
            .is_some()
    );
    assert!(
        f.session
            .on_select_item(
                1,
                &select_payload(serial),
                &f.players,
                &mut f.world,
                &mut f.server,
                0.6
            )
            .is_none(),
        "`CmdSelectItem` is ignored while `BlockedInteraction.OpenInventory` is active"
    );
    assert_eq!(
        f.session.inventories_mut().unwrap().current(1),
        Some((other, item::ADRENALINE))
    );
}

#[test]
fn marshmallow_blocks_disarming_and_pickup_search() {
    let Some(mut f) = fixture(role::CLASS_D) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    assert!(f.session.marshmallow_blocks(1, interaction::BE_DISARMED));
    assert!(f.session.marshmallow_blocks(1, interaction::GRAB_ITEMS));

    f.session
        .admin_disarm(1, &f.players, &mut f.world, &mut f.server, 0.5);
    assert!(
        !f.session.is_disarmed(1),
        "`HumanRole.AllowDisarming` refuses the target because of `BlockedInteraction.BeDisarmed`"
    );
    assert_eq!(
        f.session.inventories_mut().unwrap().current(1),
        Some((serial, item::MARSHMALLOW))
    );

    let mut search = NetworkWriter::new();
    search
        .write_u8(7)
        .write_u32(999)
        .write_f64(0.5)
        .write_f64(1.5);
    assert!(f.session.on_search(
        1,
        message_id(sl_game::pickups::SEARCH_REQUEST),
        &search.into_bytes(),
        &mut f.world,
        &mut f.server,
        0.5
    ));
    let invalidated = received(&mut f.server, 0.6).iter().any(|(_, message)| {
        unpack(message).is_ok_and(|(id, payload)| {
            id == message_id(sl_game::pickups::SEARCH_INVALIDATION)
                && payload.len() == 1
                && payload[0] == 7
        })
    });
    assert!(
        invalidated,
        "`PickupSearchCompletor` is blocked by `BlockedInteraction.GrabItems`"
    );
}

#[test]
fn marshmallow_effect_reduces_damage_and_disables_sprinting() {
    let Some(mut f) = fixture_with_holiday(role::CLASS_D, holiday::CHRISTMAS) else {
        return;
    };
    let hit = || DamageHandler::universal(40.0, translation::UNKNOWN);
    assert_eq!(
        f.session
            .deal_damage(2, hit(), None, &f.players, &mut f.world, &mut f.server, 0.4)
            .1,
        40.0
    );
    assert!(set_marshmallow_effect(&mut f, 2, 1, 0.0, 0.4));
    assert_eq!(
        f.session
            .deal_damage(2, hit(), None, &f.players, &mut f.world, &mut f.server, 0.5)
            .1,
        30.0,
        "`MarshmallowEffect.GetDamageModifier` returns 0.75 for every hitbox"
    );

    assert!(f.session.on_fpc_from_client(2, &sprint_request()));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert_eq!(
        f.session.fpc_state(2).expect("fpc").movement_state,
        state::WALKING,
        "`IStaminaModifier.SprintingDisabled` turns a sprint request into walking"
    );
}

#[test]
fn marshmallow_effect_turns_back_and_requests_holster_before_expiry() {
    let Some(mut f) = fixture_with_holiday(role::CLASS_D, holiday::CHRISTMAS) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    received(&mut f.server, 0.4);
    // `ServerSetState(1, 1.6)` expires at 2.0, so the 1.1 s threshold is crossed at 0.9 s
    // remaining.
    assert!(set_marshmallow_effect(&mut f, 1, 1, 1.6, 0.4));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.8);
    assert_eq!(marshmallow_effect_intensity(&f, 1), 1);
    assert!(
        holster_payloads(&received(&mut f.server, 0.8), serial).is_empty(),
        "the holster must wait until `TimeLeft <= TurnBackTime`"
    );

    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 1.0);
    assert_eq!(
        marshmallow_effect_intensity(&f, 1),
        u8::MAX,
        "`MarshmallowEffect.OnEffectUpdate` sets intensity 255 near the end"
    );
    let payloads = holster_payloads(&received(&mut f.server, 1.1), serial);
    assert_eq!(
        payloads.len(),
        2,
        "`IntensityChanged(1, 255)` sends the public holster RPC to every client"
    );
}

#[test]
fn marshmallow_effect_zero_to_turn_back_does_not_request_holster() {
    let Some(mut f) = fixture_with_holiday(role::CLASS_D, holiday::CHRISTMAS) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    received(&mut f.server, 0.4);
    assert!(set_marshmallow_effect(&mut f, 1, 0, 0.0, 0.4));
    assert!(set_marshmallow_effect(&mut f, 1, u8::MAX, 0.0, 0.4));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert!(
        holster_payloads(&received(&mut f.server, 0.7), serial).is_empty(),
        "`IntensityChanged(0, 255)` is ignored by `MarshmallowEffect`"
    );
}

#[test]
fn marshmallow_turn_back_holster_requires_an_equipped_marshmallow() {
    let Some(mut f) = fixture_with_holiday(role::CLASS_D, holiday::CHRISTMAS) else {
        return;
    };
    let serial = give_marshmallow(&mut f);
    let other = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::ADRENALINE,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.4,
        )
        .unwrap();
    assert!(
        f.session
            .inventories_mut()
            .unwrap()
            .force_select_for_test(1, other, &f.players, &mut f.world)
            .is_some()
    );
    received(&mut f.server, 0.4);
    assert!(set_marshmallow_effect(&mut f, 1, 1, 0.0, 0.4));
    assert!(set_marshmallow_effect(&mut f, 1, u8::MAX, 0.0, 0.4));
    step(&mut f.session, &f.players, &mut f.world, &mut f.server, 0.6);
    assert!(
        holster_payloads(&received(&mut f.server, 0.7), serial).is_empty(),
        "a marshmallow that is not the current item cannot request its holster"
    );
}
