use std::{path::Path, sync::Arc};

use super::*;
use crate::firearms::Effect;
use crate::inventory::{Inventories, ItemData, item};
use crate::player::{PlayerConfig, PlayerFactory};
use crate::roles::role;
use crate::scp914::{Config, Instance, Recipes, interact, knob, mode};
use crate::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use crate::waypoints::Waypoints;
use sl_physics::data::{ColliderFile, WorldBuilder};

const OWNER: ConnectionId = 1;
const ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn assert_output_position(actual: [f32; 3], expected: [f32; 3]) {
    // The player path uses the serialized RelativePosition before spawning overflow.
    assert!(
        sqr_distance(actual, expected) < 0.01f32.powi(2),
        "{actual:?} vs {expected:?}"
    );
}

struct Fixture {
    session: Session,
    players: Players,
    server: MirrorServer,
    world: World,
    doors: Doors,
    config: Config,
}

impl Fixture {
    fn new(physics: bool) -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let [schema, identities, roles, items, colliders] = [
            "schema/schema.json",
            "world/identities.json",
            "world/roles.json",
            "world/items.json",
            "world/colliders.json",
        ]
        .map(|path| root.join(path));
        if [&schema, &identities, &roles, &items]
            .iter()
            .any(|path| !path.exists())
            || (physics && !colliders.exists())
        {
            eprintln!("skipped: need extracted SCP-914 and pickup fixtures");
            return None;
        }
        let templates_schema = Arc::new(sl_proto::Schema::load(&schema).unwrap());
        let templates = sl_proto::Templates::load(&templates_schema, &identities).unwrap();
        let items_json = std::fs::read_to_string(&items).unwrap();
        let roles: Vec<HumanRoleData> =
            serde_json::from_slice(&std::fs::read(roles).unwrap()).unwrap();
        let mut rng = rand::thread_rng();
        let mut session = Session::new(
            Default::default(),
            templates_schema.clone(),
            RoleSpawnpoints::new(&roles, &sl_mapgen::Facility::default(), &mut rng),
            Waypoints::from_net_ids(vec![(1, [0.0; 3])]),
            None,
            20,
        );
        session.set_inventories(Inventories::new(ItemData::parse(&items_json).unwrap()));
        session.set_scp914_recipes(
            Recipes::from_items_value(&serde_json::from_str(&items_json).unwrap()).unwrap(),
        );
        let database = sl_world::ItemDatabase::load(&items, &schema).unwrap();
        for (item_type, item) in database.available(0) {
            if let Some(template) = item
                .pickup
                .as_ref()
                .and_then(|p| p.asset_id)
                .and_then(|id| templates.prefabs.get(&id))
            {
                session.add_pickup_template(item_type, template.clone(), Some(item.weight.kg()));
            }
        }
        if physics {
            let colliders = ColliderFile::load(&colliders).unwrap();
            session.set_physics(
                WorldBuilder::new(&colliders).build_with_dynamics().unwrap(),
                &World::new(),
            );
            assert!(
                session
                    .physics()
                    .and_then(sl_physics::PhysicsWorld::dynamics)
                    .is_some()
            );
        }
        let template = templates
            .scene
            .iter()
            .chain(templates.prefabs.values())
            .chain(templates.nested.values())
            .find(|template| template.behaviour_index(SCRIPT).is_some())
            .expect("regenerate identities.json with SCP-914");
        let mut world = World::new();
        let mut server = MirrorServer::new(Default::default());
        let station_id = world.spawn(
            &mut server,
            crate::objects::instantiate(template),
            None,
            0.0,
        );
        let station =
            Instance::from_template(station_id, template, [0.0; 3], ROTATION, Vec::new(), true)
                .unwrap();
        let config = Config::from_template(template).unwrap().0;
        session.scp914 = Some(station);
        let mut players = Players::new(
            PlayerFactory::new(
                templates_schema.clone(),
                &templates,
                PlayerConfig::default(),
                0,
            )
            .unwrap(),
            "salt".into(),
        );
        server.on_connected(OWNER, 0.0);
        players
            .on_add_player(&mut world, &mut server, OWNER, 0.0)
            .unwrap();
        session.on_player_added(OWNER);
        session.set_role(
            OWNER,
            role::CLASS_D,
            &players,
            &mut world,
            &mut server,
            0.0,
            &mut rng,
        );
        Some(Self {
            session,
            players,
            world,
            server,
            doors: Doors::new(templates_schema),
            config,
        })
    }

    fn station(&self) -> &Instance {
        self.session.scp914.as_ref().unwrap()
    }

    fn pickup(&mut self, item_type: i32, position: [f32; 3], locked: bool) -> u32 {
        let weight = self.session.searches.template(item_type).unwrap().1;
        self.session
            .place_pickup(
                &SpawnedPickup {
                    item_type,
                    position,
                    rotation: ROTATION,
                    weight,
                    locked,
                    source: PickupSource::Spawnpoint("test".into()),
                    deferred: None,
                },
                &mut self.world,
                &mut self.server,
                0.0,
            )
            .unwrap()
    }

    fn give(&mut self, item_type: i32) -> u16 {
        self.session
            .inventories_mut()
            .unwrap()
            .give(
                OWNER,
                item_type,
                1,
                &self.players,
                &mut self.world,
                &mut self.server,
                0.0,
            )
            .unwrap()
    }

    fn cycle(&mut self, setting: u8, mode: u8) {
        let config = Config {
            mode,
            ..self.config
        };
        let controller = &mut self.session.scp914.as_mut().unwrap().controller;
        *controller = crate::scp914::Controller::new(config, setting, true).unwrap();
        assert_eq!(
            controller.interact(interact::ACTIVATE, None),
            Some(crate::scp914::Event::BeginCycle)
        );
        let mut previous = 0.0;
        for time in [
            config.door_close_time,
            config.item_upgrade_time,
            config.door_open_time,
            config.total_sequence_time,
        ] {
            self.session.update_scp914(
                &self.players,
                &mut self.world,
                &mut self.server,
                &mut self.doors,
                time,
                time - previous,
            );
            previous = time;
        }
        assert!(!self.station().controller.upgrading());
    }
}

// --- Network cycle tests: the signals the unmodified client animates from -----------------

use mirror_proto::{Message, NetworkReader, unbatch};

/// `Scp914Sound.KnobChange` / `Scp914Sound.Upgrading`.
const SOUND_KNOB_CHANGE: u8 = 0;
const SOUND_UPGRADING: u8 = 1;

impl Fixture {
    /// The template the fixture instantiated the station from.
    fn template(&self) -> ObjectTemplate {
        self.station().template.clone()
    }

    /// `Scp914Controller._knobSetting` as the world holds it (one byte on the wire).
    fn knob_sync_var(&self) -> u8 {
        let template = self.template();
        let component = template.behaviour_index(SCRIPT).unwrap();
        let behaviour = &template.behaviours[component];
        let index = behaviour.sync_var_index("_knobSetting").unwrap();
        let id = self.station().net_id;
        self.world.get(id).unwrap().components[component]
            .state()
            .sync_vars
            .get(index)[0]
    }

    /// Moves the player onto the station's interaction collider (`StandardDistanceVerification`
    /// measures to its point).
    fn stand_at(&mut self, collider: u8) {
        let c = self
            .template()
            .colliders
            .iter()
            .find(|c| {
                c.collider_id == collider && c.target.as_ref().is_some_and(|t| t.script == SCRIPT)
            })
            .expect("regenerate identities.json: SCP-914 interaction colliders missing")
            .clone();
        let point = add(
            self.session
                .facility
                .objects
                .get(&self.station().net_id)
                .map_or([0.0; 3], |o| o.position),
            rotate(
                self.session
                    .facility
                    .objects
                    .get(&self.station().net_id)
                    .map_or(ROTATION, |o| o.rotation),
                c.point,
            ),
        );
        assert!(self.session.teleport(OWNER, point, &mut self.server, 0.0));
    }

    fn interact(&mut self, collider: u8) -> bool {
        let id = self.station().net_id;
        self.session.interact_scp914(
            OWNER,
            id,
            collider,
            &self.players,
            &mut self.world,
            &mut self.server,
            0.0,
        )
    }

    /// `RpcPlaySound` payloads sent to the observer since the last drain.
    fn drain_sounds(&mut self) -> Vec<u8> {
        let id = self.station().net_id;
        let hash = function_hash(RPC_PLAY_SOUND);
        let mut sounds = Vec::new();
        while let Some(t) = self.server.poll_transmit() {
            for m in unbatch(&t.data).unwrap().1 {
                if let Ok(Some(Message::Rpc(call))) = Message::decode(m)
                    && call.net_id == id
                    && call.function_hash == hash
                {
                    assert_eq!(call.payload.len(), 1, "RpcPlaySound carries one byte");
                    sounds.push(call.payload[0]);
                }
            }
        }
        sounds
    }

    /// Advances the cycle in 0.1s steps from its current elapsed time up to `until` seconds
    /// after activation, running the doors like the main loop does. Stops early once the
    /// controller finished the cycle.
    fn run_cycle(&mut self, until: f64) {
        let config = self.config;
        let controller = &self.station().controller;
        if !controller.upgrading() {
            return;
        }
        let mut elapsed = config.total_sequence_time - controller.remaining_cooldown();
        let mut now = 1.0;
        while elapsed < until && self.station().controller.upgrading() {
            let dt = (until - elapsed).min(0.1);
            elapsed += dt;
            now += dt;
            self.doors.update(&mut self.world, dt as f32);
            self.session.update_scp914(
                &self.players,
                &mut self.world,
                &mut self.server,
                &mut self.doors,
                now,
                dt,
            );
        }
    }

    /// Registers the station's chamber doors from the extracted room identities, like
    /// `build_round` does for the generated facility.
    fn register_doors(&mut self) {
        let station = self.station().clone();
        let names: Vec<String> = station.template.behaviours
            [station.template.behaviour_index(SCRIPT).unwrap()]
        .settings["Doors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let templates =
            sl_proto::Templates::load(&self.session.schema, &root.join("world/identities.json"))
                .unwrap();
        let mut ids = Vec::new();
        for name in names {
            let template = templates
                .nested
                .iter()
                .find(|((root, _), t)| {
                    root == "LCZ_914"
                        && t.object == name
                        && t.behaviour_index("Interactables.Interobjects.BasicNonInteractableDoor")
                            .is_some()
                })
                .map(|(_, t)| t.clone())
                .expect("914 chamber door template");
            let id = self.world.spawn(
                &mut self.server,
                crate::objects::instantiate(&template),
                None,
                0.0,
            );
            self.doors.add(id, &template, [0.0; 3], ROTATION);
            ids.push(id);
        }
        self.session.scp914.as_mut().unwrap().doors = ids;
        while self.server.poll_transmit().is_some() {}
    }
}

/// The activation reaches the client: `RpcPlaySound(Upgrading)` goes out exactly once and the
/// cycle runs. Before the collider extraction fix, `interact_scp914` found no collider on the
/// controller identity and silently dropped the interaction, so no sound and no cycle ever
/// started.
#[test]
fn scp914_activation_sends_the_upgrading_sound_once_and_starts_the_cycle() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    while f.server.poll_transmit().is_some() {}
    f.stand_at(interact::ACTIVATE);
    assert!(f.interact(interact::ACTIVATE));
    assert!(f.station().controller.upgrading());
    assert_eq!(
        f.station().controller.remaining_cooldown(),
        f.config.total_sequence_time
    );
    f.server
        .broadcast(0.5, |_| f.world.entity_states(OWNER, 0.5));
    assert_eq!(f.drain_sounds(), vec![SOUND_UPGRADING]);
    // The knob SyncVar is untouched by activation (the server re-sends the same setting).
    assert_eq!(f.knob_sync_var(), knob::ROUGH);
    f.run_cycle(f.config.total_sequence_time + 0.2);
    assert!(!f.station().controller.upgrading());
    assert!(f.drain_sounds().is_empty(), "no repeated sound events");
}

/// Knob changes sync `_knobSetting` (the client turns the knob towards it in
/// `UpdateClientsideEffects`) and play `RpcPlaySound(KnobChange)`, cycling all five settings.
#[test]
fn scp914_knob_syncs_every_setting_with_its_sound() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    while f.server.poll_transmit().is_some() {}
    f.stand_at(interact::CHANGE_MODE);
    let mut now = 1.0;
    for expected in [
        knob::COARSE,
        knob::ONE_TO_ONE,
        knob::FINE,
        knob::VERY_FINE,
        knob::ROUGH,
    ] {
        assert!(f.interact(interact::CHANGE_MODE));
        assert_eq!(f.station().controller.setting(), expected);
        assert_eq!(f.knob_sync_var(), expected);
        f.server
            .broadcast(now, |_| f.world.entity_states(OWNER, now));
        assert_eq!(f.drain_sounds(), vec![SOUND_KNOB_CHANGE]);
        // KnobChangeCooldown = 0.15: the next turn is refused until it passes.
        assert!(f.interact(interact::CHANGE_MODE));
        assert_eq!(f.station().controller.setting(), expected, "cooldown");
        assert!(f.drain_sounds().is_empty());
        now += f.config.knob_change_cooldown + 0.05;
        f.session.update_scp914(
            &f.players,
            &mut f.world,
            &mut f.server,
            &mut f.doors,
            now,
            f.config.knob_change_cooldown + 0.05,
        );
    }
}

/// A second activation during the cycle changes nothing on the wire.
#[test]
fn scp914_reactivation_during_the_cycle_is_silent() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    while f.server.poll_transmit().is_some() {}
    f.stand_at(interact::ACTIVATE);
    assert!(f.interact(interact::ACTIVATE));
    f.server
        .broadcast(0.5, |_| f.world.entity_states(OWNER, 0.5));
    assert_eq!(f.drain_sounds(), vec![SOUND_UPGRADING]);
    f.run_cycle(f.config.door_close_time + 0.1);
    assert!(f.station().controller.upgrading());
    assert!(f.interact(interact::ACTIVATE));
    assert!(f.interact(interact::CHANGE_MODE));
    f.server
        .broadcast(2.0, |_| f.world.entity_states(OWNER, 2.0));
    assert!(f.drain_sounds().is_empty());
    assert_eq!(f.knob_sync_var(), knob::ROUGH);
    f.run_cycle(f.config.total_sequence_time + 0.2);
    // After the cycle the machine starts again.
    assert!(f.interact(interact::ACTIVATE));
    assert!(f.station().controller.upgrading());
    f.server
        .broadcast(20.0, |_| f.world.entity_states(OWNER, 20.0));
    assert_eq!(f.drain_sounds(), vec![SOUND_UPGRADING]);
}

/// The chamber doors close at DoorCloseTime and open at DoorOpenTime through
/// `NetworkTargetState` — the SyncVar whose client hook (`BasicDoor.TargetStateChanged`) runs
/// the chamber door animators. Items are processed at ItemUpgradeTime, once, while closed.
#[test]
fn scp914_cycle_moves_door_sync_vars_and_processes_at_the_upgrade_time() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    f.register_doors();
    let doors = f.station().doors.clone();
    assert_eq!(doors.len(), 2);
    let target = |f: &Fixture| -> Vec<bool> {
        doors
            .iter()
            .flat_map(|&id| f.doors.target_states(&f.world, id))
            .collect()
    };
    assert!(target(&f).iter().all(|&open| open));
    let intake = f.station().intake_position;
    // OneToOne keeps the flashlight itself, so the moved pickup is easy to track.
    let config = Config {
        mode: mode::DROPPED,
        ..f.config
    };
    let controller = &mut f.session.scp914.as_mut().unwrap().controller;
    *controller = crate::scp914::Controller::new(config, knob::ONE_TO_ONE, true).unwrap();
    let pickup = f.pickup(item::FLASHLIGHT, intake, false);
    while f.server.poll_transmit().is_some() {}
    f.stand_at(interact::ACTIVATE);
    assert!(f.interact(interact::ACTIVATE));

    // Just before DoorCloseTime the doors are still open and nothing is processed.
    f.run_cycle(f.config.door_close_time - 0.05);
    assert!(target(&f).iter().all(|&open| open));
    assert!(f.world.get(pickup).is_some());
    assert_eq!(
        f.world.get(pickup).unwrap().position,
        intake,
        "no early processing"
    );
    // DoorCloseTime: both doors' TargetState goes false (their animators close them).
    f.run_cycle(f.config.door_close_time + 0.05);
    assert!(target(&f).iter().all(|&open| !open));
    assert!(f.station().controller.upgrading());
    // The state reaches observers as entity state on the doors' own identities.
    let states = f.world.entity_states(OWNER, 5.0);
    for &id in &doors {
        assert!(
            states
                .iter()
                .any(|m| matches!(m, Message::EntityState { net_id, .. } if *net_id == id)),
            "door {id} state sent"
        );
    }
    // ItemUpgradeTime: the pickup is processed and moved to the output chamber, once.
    f.run_cycle(f.config.item_upgrade_time + 0.05);
    let views = f.session.searches.pickup_views(&f.world);
    assert_eq!(views.len(), 1, "one processing result");
    assert_output_position(views[0].position, f.station().output_position);
    // DoorOpenTime: the doors open again while the cycle is still running.
    f.run_cycle(f.config.door_open_time + 0.05);
    assert!(target(&f).iter().all(|&open| open));
    assert!(f.station().controller.upgrading());
    // TotalSequenceTime: the cycle resets, no further door or sound events.
    f.run_cycle(f.config.total_sequence_time + 0.2);
    assert!(!f.station().controller.upgrading());
    assert!(target(&f).iter().all(|&open| open));
    // The activation sound went out once at the start; nothing new since.
    f.server
        .broadcast(30.0, |_| f.world.entity_states(OWNER, 30.0));
    assert_eq!(f.drain_sounds(), vec![SOUND_UPGRADING]);
    f.server
        .broadcast(31.0, |_| f.world.entity_states(OWNER, 31.0));
    assert!(f.drain_sounds().is_empty());
    let views = f.session.searches.pickup_views(&f.world);
    assert_eq!(views.len(), 1, "no second processing");
}

/// All five knob settings run a full network cycle from a real interaction.
#[test]
fn scp914_every_knob_setting_runs_a_network_cycle() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    while f.server.poll_transmit().is_some() {}
    f.stand_at(interact::CHANGE_MODE);
    let mut now = 1.0;
    for setting in [
        knob::ROUGH,
        knob::COARSE,
        knob::ONE_TO_ONE,
        knob::FINE,
        knob::VERY_FINE,
    ] {
        assert_eq!(f.station().controller.setting(), setting);
        assert_eq!(f.knob_sync_var(), setting);
        let config = Config {
            mode: mode::DROPPED,
            ..f.config
        };
        let controller = &mut f.session.scp914.as_mut().unwrap().controller;
        *controller = crate::scp914::Controller::new(config, setting, true).unwrap();
        f.stand_at(interact::ACTIVATE);
        assert!(f.interact(interact::ACTIVATE));
        f.server
            .broadcast(now, |_| f.world.entity_states(OWNER, now));
        assert_eq!(f.drain_sounds(), vec![SOUND_UPGRADING]);
        let intake = f.station().intake_position;
        f.pickup(item::FLASHLIGHT, intake, false);
        f.run_cycle(f.config.total_sequence_time + 0.2);
        assert!(!f.station().controller.upgrading());
        assert_eq!(f.station().controller.setting(), setting, "setting kept");
        // Rough always destroys the flashlight; Coarse may keep or destroy it (a random
        // choice); the other settings always produce something at the output chamber.
        let views = f.session.searches.pickup_views(&f.world);
        match setting {
            knob::ROUGH => assert!(views.is_empty(), "rough destroys the flashlight"),
            knob::COARSE => assert!(
                views
                    .iter()
                    .all(|p| sqr_distance(p.position, f.station().output_position) < 0.01),
                "coarse output stays at the output chamber, got {views:?}"
            ),
            _ => assert!(
                !views.is_empty()
                    && views
                        .iter()
                        .all(|p| sqr_distance(p.position, f.station().output_position) < 0.01),
                "setting {setting}: contents moved to the output, got {views:?}"
            ),
        }
        for view in views {
            f.session.searches.remove_tracked(view.net_id);
            f.world.destroy(&mut f.server, view.net_id, now);
        }
        while f.server.poll_transmit().is_some() {}
        // Advance past the interaction cooldown and turn the knob to the next setting.
        now += 0.2;
        f.session.update_scp914(
            &f.players,
            &mut f.world,
            &mut f.server,
            &mut f.doors,
            now,
            0.2,
        );
        if setting != knob::VERY_FINE {
            f.stand_at(interact::CHANGE_MODE);
            assert!(f.interact(interact::CHANGE_MODE));
            f.server
                .broadcast(now, |_| f.world.entity_states(OWNER, now));
            assert_eq!(f.drain_sounds(), vec![SOUND_KNOB_CHANGE]);
            now += f.config.knob_change_cooldown + 0.05;
            f.session.update_scp914(
                &f.players,
                &mut f.world,
                &mut f.server,
                &mut f.doors,
                now,
                f.config.knob_change_cooldown + 0.05,
            );
        }
    }
}

/// A late joiner gets the current knob setting in the spawn payload (the only state the
/// original syncs; `IsUpgrading` is server-only, so a mid-cycle joiner sees an idle machine
/// until the doors move).
#[test]
fn scp914_late_join_receives_the_knob_setting_in_the_spawn_state() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    while f.server.poll_transmit().is_some() {}
    f.stand_at(interact::CHANGE_MODE);
    assert!(f.interact(interact::CHANGE_MODE));
    assert_eq!(f.station().controller.setting(), knob::COARSE);
    const LATE: ConnectionId = 2;
    f.server.on_connected(LATE, 1.0);
    f.world.add_player(
        &mut f.server,
        LATE,
        sl_net::world::NetObject::new(0, 1, vec![]),
        1.0,
    );
    f.server.flush(1.1);
    let id = f.station().net_id;
    let component = f.template().behaviour_index(SCRIPT).unwrap();
    let mut spawn_payload = None;
    while let Some(t) = f.server.poll_transmit() {
        if t.conn != LATE {
            continue;
        }
        for m in unbatch(&t.data).unwrap().1 {
            if let Ok(Some(Message::Spawn(spawn))) = Message::decode(m)
                && spawn.net_id == id
            {
                spawn_payload = spawn.payload.clone();
            }
        }
    }
    let payload = spawn_payload.expect("station spawn sent to the late joiner");
    // NetworkIdentity.SerializeServer: the component mask, then each component's
    // length-prefixed body; the controller's initial SyncVars are the knob setting byte.
    let mut reader = NetworkReader::new(&payload);
    let mask = reader.read_var_u64().unwrap();
    assert_ne!(mask & (1 << component), 0, "controller component present");
    for i in 0..=component {
        if mask & (1 << i) == 0 {
            continue;
        }
        let len = reader.read_u8().unwrap() as usize;
        let body = reader.read_bytes(len).unwrap();
        if i == component {
            assert_eq!(body.last(), Some(&knob::COARSE), "initial _knobSetting");
        }
    }
}

/// A round restart mid-cycle rebuilds the station from its template (`build_round` →
/// `add_scp914`): the new machine is idle at Rough, and a fresh activation works. The old
/// cycle's timers die with the old Session, like the original's scene reload.
#[test]
fn scp914_round_restart_mid_cycle_resets_the_machine() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    while f.server.poll_transmit().is_some() {}
    f.stand_at(interact::CHANGE_MODE);
    assert!(f.interact(interact::CHANGE_MODE));
    // The knob cooldown (0.15s) blocks activation until it passes.
    f.session.update_scp914(
        &f.players,
        &mut f.world,
        &mut f.server,
        &mut f.doors,
        1.0,
        f.config.knob_change_cooldown + 0.05,
    );
    f.stand_at(interact::ACTIVATE);
    assert!(f.interact(interact::ACTIVATE));
    f.run_cycle(f.config.item_upgrade_time - 1.0);
    assert!(f.station().controller.upgrading());
    // The restart: the world's scene objects are cleared and the station is rebuilt from the
    // same template, exactly like `build_round` does for the new round.
    let template = f.template();
    f.world.clear_scene();
    let new_id = f.world.spawn(
        &mut f.server,
        crate::objects::instantiate(&template),
        None,
        20.0,
    );
    f.session.scp914 = Some(
        Instance::from_template(new_id, &template, [0.0; 3], ROTATION, Vec::new(), true).unwrap(),
    );
    assert!(!f.station().controller.upgrading());
    assert_eq!(f.station().controller.setting(), knob::ROUGH);
    assert_eq!(f.station().controller.remaining_cooldown(), 0.0);
    assert_eq!(f.knob_sync_var(), knob::ROUGH);
    while f.server.poll_transmit().is_some() {}
    // The rebuilt machine activates again and sends its sound on the new net id.
    f.stand_at(interact::ACTIVATE);
    assert!(f.interact(interact::ACTIVATE));
    assert!(f.station().controller.upgrading());
    f.server
        .broadcast(21.0, |_| f.world.entity_states(OWNER, 21.0));
    assert_eq!(f.drain_sounds(), vec![SOUND_UPGRADING]);
    f.run_cycle(f.config.total_sequence_time + 0.2);
    assert!(!f.station().controller.upgrading());
}

#[test]
fn scp914_converts_loaded_weapon_at_chamber_boundary_without_leaking_the_old_body() {
    let Some(mut f) = Fixture::new(true) else {
        return;
    };
    let center = f.station().intake_position;
    let offset = f.station().intake_half_extents()[0];
    let edge = add(center, [offset + 0.001, 0.0, 0.0]);
    assert!(!f.station().contains(edge));
    let original = f.pickup(item::GUN_FSP9, edge, false);
    let outside = f.pickup(item::GUN_FSP9, add(center, [offset + 1.0, 0.0, 0.0]), false);
    let locked = f.pickup(item::GUN_FSP9, center, true);
    let serial = f.session.searches.pickup_serial(original).unwrap();
    let rounds = f
        .session
        .inventories
        .as_ref()
        .unwrap()
        .firearms
        .scp914_ammo(serial)
        .unwrap()
        .1;
    assert!(rounds > 0);
    f.cycle(knob::FINE, mode::DROPPED);
    assert!(f.world.get(original).is_none());
    assert!(f.world.get(outside).is_some() && f.world.get(locked).is_some());
    let output = f.session.searches.pickup_views(&f.world);
    let gun = output
        .iter()
        .find(|p| p.item_type == item::GUN_CROSSVEC)
        .unwrap();
    let ammo = output.iter().find(|p| p.item_type == item::AMMO_9).unwrap();
    assert_eq!(ammo.saved_ammo, Some(rounds));
    assert_eq!(gun.position, f.station().move_to_output(edge));
    let inv = f.session.inventories.as_ref().unwrap();
    assert!(inv.firearms.get(serial).is_none());
    assert_eq!(inv.firearms.get(gun.serial).unwrap().magazine_ammo(), 0);
    f.session.update_pickup_dynamics(
        &mut f.world,
        &mut f.server,
        f.config.total_sequence_time,
        0.0,
    );
    let sim = f.session.physics().unwrap().dynamics().unwrap();
    assert!(sim.motion(original).is_none());
    assert!(sim.motion(gun.net_id).is_some());
    assert!(sim.motion(ammo.net_id).is_some());
    assert!(sim.motion(outside).is_some());
    assert!(output.iter().all(|p| p.serial != serial));
}

#[test]
fn scp914_recharges_the_same_disruptor_serial_on_the_ground_and_in_inventory() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let intake = f.station().intake_position;
    assert!(f.session.teleport(OWNER, intake, &mut f.server, 0.0));
    let ground = f.pickup(item::PARTICLE_DISRUPTOR, intake, false);
    let ground_serial = f.session.searches.pickup_serial(ground).unwrap();
    let held = f.give(item::PARTICLE_DISRUPTOR);
    let inv = f.session.inventories_mut().unwrap();
    for serial in [held, ground_serial] {
        inv.initialize_pickup(serial, item::PARTICLE_DISRUPTOR, AddReason::StartingItem);
        assert_eq!(inv.firearms.get(serial).unwrap().magazine_ammo(), 0);
    }
    inv.take_outbox();
    f.cycle(knob::FINE, mode::DROPPED_AND_INVENTORY);
    assert_eq!(
        f.session.searches.pickup_serial(ground),
        Some(ground_serial)
    );
    assert_output_position(
        f.world.get(ground).unwrap().position,
        f.station().output_position,
    );
    let inv = f.session.inventories_mut().unwrap();
    assert!(inv.contains_serial(held));
    let max = inv
        .firearms
        .templates
        .get(item::PARTICLE_DISRUPTOR)
        .unwrap()
        .ammo_max(0);
    assert!(max > 0);
    let messages = inv.take_outbox();
    for serial in [held, ground_serial] {
        assert_eq!(inv.firearms.get(serial).unwrap().magazine_ammo(), max);
        assert!(messages.iter().any(|out| out.serial == serial && matches!(&out.effect,
            Effect::Rpc { payload, .. } if payload.len() == 7 && payload[1..3] == serial.to_le_bytes() && payload[3..] == (max + 1).to_le_bytes())));
    }
}

#[test]
fn scp914_rough_consumes_inventory_scp244_jars() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let first = f.give(item::SCP244A);
    let second = f.give(item::SCP244B);
    f.session.scp914_upgrade_inventory(
        OWNER,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        knob::ROUGH,
        false,
    );
    let inventory = f.session.inventories().unwrap();
    assert!(!inventory.contains_serial(first));
    assert!(!inventory.contains_serial(second));
    assert!(f.session.searches.pickup_views(&f.world).is_empty());
}

#[test]
fn scp914_very_fine_consumes_inventory_scp2176_when_no_result_is_returned() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let serial = f.give(item::SCP2176);
    f.session.scp914_upgrade_inventory_with_random(
        OWNER,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        knob::VERY_FINE,
        false,
        || 0.1,
    );
    assert!(!f.session.inventories().unwrap().contains_serial(serial));
    assert!(f.session.searches.pickup_views(&f.world).is_empty());
}

#[test]
fn scp914_rough_consumes_an_inventory_scp2176() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let serial = f.give(item::SCP2176);
    assert!(
        f.session
            .inventories()
            .unwrap()
            .items(OWNER)
            .iter()
            .any(|(s, _)| *s == serial)
    );
    f.session.scp914_upgrade_inventory(
        OWNER,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        knob::ROUGH,
        false,
    );
    assert!(
        !f.session
            .inventories()
            .unwrap()
            .items(OWNER)
            .iter()
            .any(|(s, _)| *s == serial)
    );
}

#[test]
fn scp914_places_upgrade_overflow_near_the_player() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let intake = f.station().intake_position;
    assert!(f.session.teleport(OWNER, intake, &mut f.server, 0.0));
    let source = f.give(item::SCP1344);
    while f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            OWNER,
            item::COIN,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.0,
        )
        .is_some()
    {}
    f.cycle(knob::ONE_TO_ONE, mode::DROPPED_AND_INVENTORY);
    let inventory = f.session.inventories.as_ref().unwrap();
    assert!(!inventory.contains_serial(source));
    assert!(
        inventory
            .items(OWNER)
            .iter()
            .any(|&(_, kind)| kind == item::GRENADE_FLASH)
    );
    let pickups = f.session.searches.pickup_views(&f.world);
    assert_eq!(pickups.len(), 1);
    assert_eq!(pickups[0].item_type, item::ADRENALINE);
    assert_output_position(pickups[0].position, f.station().output_position);
}

#[test]
fn scp914_rerolls_the_same_weapon_without_unloading_or_replacing_it() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let id = f.pickup(item::GUN_FSP9, f.station().intake_position, false);
    let serial = f.session.searches.pickup_serial(id).unwrap();
    let inv = f.session.inventories_mut().unwrap();
    let ammo = inv.firearms.scp914_ammo(serial).unwrap();
    inv.take_outbox();
    f.cycle(knob::ONE_TO_ONE, mode::DROPPED);
    assert_eq!(f.session.searches.pickup_serial(id), Some(serial));
    assert_output_position(
        f.world.get(id).unwrap().position,
        f.station().output_position,
    );
    assert_eq!(f.session.searches.pickup_views(&f.world).len(), 1);
    let inv = f.session.inventories_mut().unwrap();
    assert_eq!(inv.firearms.scp914_ammo(serial), Some(ammo));
    let code = inv.firearms.attachment_code(serial).unwrap();
    assert!(inv.take_outbox().iter().any(|out| out.serial == serial
        && matches!(out.effect, Effect::AttachmentCode(sent_code) if sent_code == code)));
}

#[test]
fn scp914_recharges_an_upgraded_radio_without_changing_its_settings() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let intake = f.station().intake_position;
    assert!(f.session.teleport(OWNER, intake, &mut f.server, 0.0));
    let serial = f.give(item::RADIO);
    {
        let inv = f.session.inventories_mut().unwrap();
        assert!(inv.on_radio_command(OWNER, &[2])); // LR wraps to SR (15.0 has two ranges)
        inv.update(3600.0);
        let state = inv.radio_state(serial).unwrap();
        assert_eq!(state.range, 0);
        assert!(
            state.battery < 0.9,
            "the radio must start partially drained"
        );
        // Prime the change cache with the drained status, as the normal frame update would.
        assert_eq!(inv.take_radio_updates(&f.players).len(), 1);
    }

    f.cycle(knob::ONE_TO_ONE, mode::DROPPED_AND_INVENTORY);

    {
        let inv = f.session.inventories.as_ref().unwrap();
        assert!(
            inv.items(OWNER)
                .iter()
                .any(|&(s, t)| s == serial && t == item::RADIO)
        );
        let state = inv.radio_state(serial).unwrap();
        assert!(state.enabled);
        assert_eq!(state.range, 0);
        assert_eq!(state.battery, 1.0);
    }
    let messages = f
        .session
        .inventories
        .as_mut()
        .unwrap()
        .take_radio_updates(&f.players);
    assert_eq!(messages.len(), 1);
    let (id, bytes) = mirror_proto::unpack(&messages[0]).unwrap();
    assert_eq!(
        id,
        mirror_proto::message_id(crate::item_states::RADIO_STATUS)
    );
    let mut r = NetworkReader::new(bytes);
    assert_eq!(r.read_i8().unwrap(), 0);
    assert_eq!(r.read_u8().unwrap(), 100);
    assert_eq!(r.read_u32().unwrap(), f.players.get(OWNER).unwrap().net_id);
}

#[test]
fn scp914_recharges_a_dropped_radio_without_sending_a_status_message() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let intake = f.station().intake_position;
    assert!(f.session.teleport(OWNER, intake, &mut f.server, 0.0));
    let serial = f.give(item::RADIO);
    f.session.inventories_mut().unwrap().update(600.0);
    let id = f
        .session
        .searches
        .drop_item(
            OWNER,
            serial,
            intake,
            f.session.inventories.as_mut().unwrap(),
            &f.players,
            &mut f.world,
            &mut f.server,
            0.0,
            &Waypoints::default(),
        )
        .unwrap();
    assert_eq!(f.session.searches.pickup_serial(id), Some(serial));
    let before = f
        .session
        .inventories
        .as_ref()
        .unwrap()
        .radio_state(serial)
        .unwrap();
    assert!(
        before.battery < 1.0,
        "the radio must start partially drained"
    );
    // No held radio remains, so priming the cache here also covers the pickup-only path.
    assert_eq!(
        f.session
            .inventories
            .as_mut()
            .unwrap()
            .take_radio_updates(&f.players)
            .len(),
        1
    );

    f.cycle(knob::ONE_TO_ONE, mode::DROPPED);

    assert_eq!(f.session.searches.pickup_serial(id), Some(serial));
    assert_output_position(
        f.world.get(id).unwrap().position,
        f.station().output_position,
    );
    let after = f
        .session
        .inventories
        .as_ref()
        .unwrap()
        .radio_state(serial)
        .unwrap();
    assert_eq!(after.battery, 1.0);
    assert_eq!(after.enabled, before.enabled);
    assert_eq!(after.range, before.range);
    assert!(
        f.session
            .inventories
            .as_mut()
            .unwrap()
            .take_radio_updates(&f.players)
            .is_empty()
    );
}

#[test]
fn scp914_adds_armor_results_even_when_another_armor_is_carried() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    let intake = f.station().intake_position;
    assert!(f.session.teleport(OWNER, intake, &mut f.server, 0.0));
    let light = f.give(item::ARMOR_LIGHT);
    let combat = f.give(item::ARMOR_COMBAT);
    f.cycle(knob::FINE, mode::DROPPED_AND_INVENTORY);
    let inv = f.session.inventories.as_ref().unwrap();
    assert!(!inv.contains_serial(light));
    assert!(!inv.contains_serial(combat));
    let armor: Vec<_> = inv
        .items(OWNER)
        .into_iter()
        .filter_map(|(_, kind)| inv.is_armor(kind).then_some(kind))
        .collect();
    assert_eq!(armor, [item::ARMOR_COMBAT, item::ARMOR_HEAVY]);
    assert!(f.session.searches.pickup_views(&f.world).is_empty());
}

/// Flashlight on Fine becomes a Radio: the extracted
/// `StandardItemProcessor._fineOutputs` for ItemType 15 is the single
/// choice [12], so the dropped-pickup cycle must produce exactly one
/// Radio pickup on the output side. (OneToOne keeping the flashlight is
/// already covered by the door-cycle test above.)
#[test]
fn scp914_fine_turns_a_dropped_flashlight_into_a_radio() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let fixtures_ready = [
        "schema/schema.json",
        "world/identities.json",
        "world/roles.json",
        "world/items.json",
    ]
    .iter()
    .all(|p| root.join(p).exists());
    if !fixtures_ready {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing SCP-914 fixtures"
        );
    }
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    f.register_doors();
    let intake = f.station().intake_position;
    let config = Config {
        mode: mode::DROPPED,
        ..f.config
    };
    let controller = &mut f.session.scp914.as_mut().unwrap().controller;
    *controller = crate::scp914::Controller::new(config, knob::FINE, true).unwrap();
    let _pickup = f.pickup(item::FLASHLIGHT, intake, false);
    f.stand_at(interact::ACTIVATE);
    assert!(f.interact(interact::ACTIVATE));
    f.run_cycle(f.config.total_sequence_time + 0.2);
    assert!(!f.station().controller.upgrading());
    let views = f.session.searches.pickup_views(&f.world);
    assert_eq!(views.len(), 1, "one processing result");
    assert_eq!(
        views[0].item_type,
        item::RADIO,
        "Fine turns the flashlight into a radio"
    );
    assert_output_position(views[0].position, f.station().output_position);
}
