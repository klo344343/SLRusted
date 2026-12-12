//! The cola drinks: SCP-207 heals 30 and ticks damage over the extracted stacks, stacking up
//! to the maximum, mixing it with Anti-SCP-207 explodes the drinker and SCP-500 cures the
//! effect. Needs the extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use sl_game::damage::{DamageHandler, translation};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

/// A session with one Class-D on connection 1, damaged to 60, at `now = 1.0`.
struct Setup {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    now: f64,
}

/// One update step.
fn step(
    session: &mut Session,
    players: &Players,
    world: &mut World,
    server: &mut MirrorServer,
    ready: &[(ConnectionId, String)],
    now: f64,
) {
    session.update(players, world, server, ready, now);
}

fn setup() -> Option<Setup> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/items.json",
        "world/roles.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = sl_mapgen::MapGenerator::new(&sl_mapgen::MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[4]).unwrap()).unwrap();
    let item_data = ItemData::parse(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let (mut map, _) = map_objects(&facility, &templates);
    let mut clock = 0;
    apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
    let mut anchors = Vec::new();
    for o in map {
        let net_id = world.spawn(&mut server, o.object, None, 0.0);
        if o.template.net_id_waypoint {
            anchors.push((net_id, o.world_position));
        }
    }
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::from_net_ids(anchors),
        None,
        20,
    );
    session.set_inventories(Inventories::new(item_data));
    session.set_grenade_templates(&templates);
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    server.on_connected(1, 0.0);
    players
        .on_add_player(&mut world, &mut server, 1, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    session.force_start(&mut world, 0.0);
    let mut now = 1.0;
    session.set_role(
        1,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        now,
        &mut rng,
    );
    let ready = [(1, "unit".into())];
    now += 0.1;
    step(&mut session, &players, &mut world, &mut server, &ready, now);
    // Deal 40: the cola's instant heal must be visible over the full starting health.
    session.deal_damage(
        1,
        DamageHandler::universal(40.0, translation::UNKNOWN),
        None,
        &players,
        &mut world,
        &mut server,
        now,
    );
    now += 0.1;
    step(&mut session, &players, &mut world, &mut server, &ready, now);
    let health = session.health(1).unwrap();
    assert!((health.health - 60.0).abs() < 0.01, "{}", health.health);
    Some(Setup {
        session,
        players,
        world,
        server,
        now,
    })
}

impl Setup {
    /// One update step.
    fn step(&mut self) {
        self.now += 0.1;
        let ready = [(1, "unit".into())];
        self.session.update(
            &self.players,
            &mut self.world,
            &mut self.server,
            &ready,
            self.now,
        );
    }

    /// Gives and selects `item`, starts its use and waits for the activation and consumption.
    fn drink(&mut self, item_type: i32) {
        let serial = {
            let inv = self.session.inventories_mut().unwrap();
            let serial = inv
                .give(
                    1,
                    item_type,
                    1,
                    &self.players,
                    &mut self.world,
                    &mut self.server,
                    self.now,
                )
                .unwrap();
            inv.select(1, &serial.to_le_bytes(), &self.players, &mut self.world)
                .unwrap();
            serial
        };
        let mut payload = vec![0];
        payload.extend_from_slice(&serial.to_le_bytes());
        assert!(
            self.session
                .on_usable(1, &payload, &mut self.server, self.now)
        );
        for _ in 0..40 {
            self.step();
        }
    }
}

/// The health drops between two updates, one entry per cola tick.
fn tick_drops(s: &mut Setup, steps: usize) -> Vec<f32> {
    let mut previous = s.session.health(1).unwrap().health;
    let mut drops = Vec::new();
    for _ in 0..steps {
        s.step();
        let health = s.session.health(1).unwrap().health;
        if health < previous - 0.01 {
            drops.push(previous - health);
        }
        previous = health;
    }
    drops
}

#[test]
fn cola_heals_stacks_and_ticks_damage() {
    let Some(mut s) = setup() else {
        return;
    };
    s.drink(item::SCP207);
    // Scp207.OnEffectsActivated: ServerHeal(30) on top of the 60.
    let after_activation = s.session.health(1).unwrap().health;
    assert!(
        (after_activation - 90.0).abs() < 0.5,
        "health after activation: {after_activation}"
    );
    // Scp207.OnTick at intensity 1: StackMultipliers[1].DamageAmount (1.5) times the
    // standing-still multiplier (0.1).
    let first = tick_drops(&mut s, 100);
    let tick = first.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(
        (tick - 0.15).abs() < 0.01,
        "unexpected first-stack tick: {first:?}"
    );
    // A second cola raises the intensity: the same tick uses StackMultipliers[2] (2.5).
    s.drink(item::SCP207);
    let second = tick_drops(&mut s, 100);
    let stacked = second.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(
        (stacked - 0.25).abs() < 0.01,
        "the second cola did not raise the tick damage: {second:?}"
    );
}

/// `CustomPlayerEffects.Scp207.OnTick`: `Vitality.CheckPlayer` suppresses every damage tick.
/// The cola still heals, stacks and keeps its speed; only its damage must stop.
#[test]
fn vitality_suppresses_scp207_tick_damage() {
    let Some(mut s) = setup() else {
        return;
    };
    assert!(
        s.session
            .enable_effect(1, "Vitality", 30.0, &s.players, &mut s.world)
    );
    assert!(s.session.effect_intensity(1, "Vitality") > 0);
    s.drink(item::SCP207);
    let after_activation = s.session.health(1).unwrap().health;
    assert!(
        (after_activation - 90.0).abs() < 0.5,
        "health after activation: {after_activation}"
    );
    let drops = tick_drops(&mut s, 100);
    assert!(
        drops.is_empty(),
        "Vitality must stop every SCP-207 tick: {drops:?}"
    );
    assert_eq!(s.session.effect_intensity(1, "Scp207"), 1);
}

#[test]
fn mixing_the_colas_explodes_the_drinker() {
    let Some(mut s) = setup() else {
        return;
    };
    s.drink(item::SCP207);
    let alive = s.session.health(1).unwrap().health;
    assert!(alive > 0.0);
    // The anti-cola conflicts with the cola: it is disabled and the drinker explodes after
    // CokeBase.ConflictExplosionDelay.
    s.drink(item::ANTI_SCP207);
    for _ in 0..40 {
        s.step();
    }
    assert!(
        s.session.health(1).is_none(),
        "the mixed colas did not explode the drinker"
    );
}

#[test]
fn scp500_cures_the_cola_effect() {
    let Some(mut s) = setup() else {
        return;
    };
    s.drink(item::SCP207);
    let before = s.session.health(1).unwrap().health;
    for _ in 0..100 {
        s.step();
    }
    assert!(
        s.session.health(1).unwrap().health < before,
        "the cola did not tick"
    );
    // SCP-500: UseMedicalItem disables the cola (CokeBase.IsHealable) and heals to full.
    s.drink(item::SCP500);
    let healed = s.session.health(1).unwrap().health;
    for _ in 0..100 {
        s.step();
    }
    let after = s.session.health(1).unwrap().health;
    assert!((after - 100.0).abs() < 0.01, "not fully healed: {after}");
    assert!(
        (after - healed).abs() < 0.01,
        "the cola kept ticking after the cure: {healed} -> {after}"
    );
}

/// `setup`'s one-liner for a session on one connection, kept by the tests below.
fn anti_coke(s: &mut Setup) {
    s.drink(item::ANTI_SCP207);
    assert_eq!(
        s.session.effect_intensity(1, "AntiScp207"),
        1,
        "the anti-cola did not activate"
    );
}

fn hit(s: &mut Setup, damage: f32, translation_id: u8) -> bool {
    let (outcome, _) = s.session.deal_damage(
        1,
        DamageHandler::universal(damage, translation_id),
        None,
        &s.players,
        &mut s.world,
        &mut s.server,
        s.now,
    );
    s.session.health(1).is_some() && outcome != sl_game::damage::Outcome::Death
}

#[test]
fn anti_scp207_saves_from_a_lethal_hit_once() {
    let Some(mut s) = setup() else {
        return;
    };
    anti_coke(&mut s);
    let before = s.session.health(1).unwrap().health;
    assert!(before > 1.0);
    // A lethal bullet wound: AntiScp207.GetDamageModifier saves the drinker at 1 HP and the
    // effect is disabled (the AHP process is cleared too).
    assert!(hit(&mut s, 200.0, translation::BULLET_WOUNDS));
    let saved = s.session.health(1).unwrap();
    assert!((saved.health - 1.0).abs() < 0.01, "{}", saved.health);
    assert_eq!(saved.ahp.value(), 0.0);
    assert_eq!(
        s.session.effect_intensity(1, "AntiScp207"),
        0,
        "effect still on"
    );
    // `DamageImmunityTime` (0.75 s): everything takes nothing.
    assert!(hit(&mut s, 200.0, translation::BULLET_WOUNDS));
    assert!((s.session.health(1).unwrap().health - 1.0).abs() < 0.01);
    // Past 0.75 s but inside `TeslaImmunityTime` (2 s) only tesla damage is zeroed.
    for _ in 0..8 {
        s.step();
    }
    assert!(hit(&mut s, 200.0, translation::TESLA));
    assert!(
        s.session.health(1).is_some(),
        "tesla immunity expired early"
    );
    // A non-tesla hit after the short window kills: the effect is disabled.
    for _ in 0..8 {
        s.step();
    }
    let lethal = s.session.deal_damage(
        1,
        DamageHandler::universal(200.0, translation::BULLET_WOUNDS),
        None,
        &s.players,
        &mut s.world,
        &mut s.server,
        s.now,
    );
    assert_eq!(lethal.0, sl_game::damage::Outcome::Death);
    assert!(s.session.health(1).is_none());
}

#[test]
fn anti_scp207_never_saves_from_its_own_translations() {
    let Some(mut s) = setup() else {
        return;
    };
    anti_coke(&mut s);
    // `GetDamageModifier` returns 1 for the cola's own damage; the save never runs.
    let (outcome, _) = s.session.deal_damage(
        1,
        DamageHandler::universal(200.0, translation::SCP207),
        None,
        &s.players,
        &mut s.world,
        &mut s.server,
        s.now,
    );
    assert_eq!(outcome, sl_game::damage::Outcome::Death);
    assert!(s.session.health(1).is_none());
}
