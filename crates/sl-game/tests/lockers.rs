//! Lockers of a generated facility: the distributors' structures and locker contents spawned,
//! SCP pedestals opened only with their permissions (their item unlocked on the first opening),
//! wall medkits opened by anyone, and what waits for a named door spawned when it opens. Needs
//! the extracted data (skipped otherwise).

mod locker_fixtures;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use mirror_proto::NetworkWriter;
use sl_game::distribution::{Distribution, door_names};
use sl_game::doors::{Doors, permission};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::lockers::{LockerAnimations, LockerInteraction, LockerPanelSet};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::pickups::LockerRef;
use sl_mapgen::{DotNetRandom, MapGenData, MapGenerator, SpawnedStructure};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_proto::Templates;

/// `PickupSyncInfo.Locked` of a pickup.
fn locked(world: &World, templates: &Templates, pickup: u32) -> bool {
    let o = world.get(pickup).unwrap();
    let t = &templates.prefabs[&o.asset_id];
    let (c, i) = t
        .behaviours
        .iter()
        .enumerate()
        .find_map(|(c, b)| b.sync_var_index("Info").map(|i| (c, i)))
        .unwrap();
    o.components[c].state().sync_vars.get(i)[7] & 1 != 0
}

fn select(session: &mut Session, serial: u16, players: &Players, world: &mut World) {
    let mut w = NetworkWriter::new();
    w.write_u16(serial);
    session
        .inventories_mut()
        .unwrap()
        .select(1, w.as_bytes(), players, world);
}

#[test]
fn lockers_pedestals_and_door_spawns() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let needed = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/locker_anim.json",
        "world/roles.json",
        "world/items.json",
    ];
    if !locker_fixtures::available(needed.map(|p| root.join(p)).iter().map(|p| p.as_path())) {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates = Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let mapgen = MapGenData::load(root.join("world/mapgen.json")).unwrap();
    let facility = MapGenerator::new(&mapgen).unwrap().generate(12345);
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let (mut map, _) = map_objects(&facility, &templates);
    let mut clock = 0;
    apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
    let mut doors = Doors::new(schema.clone());
    let mut owners = HashMap::new();
    let mut anchors = Vec::new();
    for o in map {
        let key = (o.instance, o.path.clone());
        let anchor = o.template.net_id_waypoint.then_some(o.world_position);
        let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
        let net_id = world.spawn(&mut server, o.object, None, 0.0);
        doors.add(net_id, &t, p, r);
        owners.insert(key, net_id);
        if let Some(p) = anchor {
            anchors.push((net_id, p));
        }
    }

    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(root.join("world/roles.json")).unwrap())
            .unwrap();
    let mut rng = rand::thread_rng();
    let ordinary_waypoints = Waypoints::from_net_ids(anchors.clone());
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::from_net_ids(anchors),
        None,
        20,
    );
    let items_json = std::fs::read_to_string(root.join("world/items.json")).unwrap();
    session.set_inventories(Inventories::new(ItemData::parse(&items_json).unwrap()));
    let db = sl_world::ItemDatabase::load(
        root.join("world/items.json"),
        root.join("schema/schema.json"),
    )
    .unwrap();
    let available = db.available(0);
    for (&item_type, i) in &available {
        if let Some(t) = i
            .pickup
            .as_ref()
            .and_then(|p| p.asset_id)
            .and_then(|a| templates.prefabs.get(&a))
        {
            session.add_pickup_template(item_type, t.clone(), Some(i.weight.kg()));
        }
    }

    // The distributors, as the server runs them.
    let mut dist_rng = DotNetRandom::new(7);
    let mut structures =
        sl_mapgen::distribute_structures(&mapgen, &facility, &mut dist_rng).unwrap();
    let (template, ewl) = mapgen
        .structures
        .templates
        .iter()
        .enumerate()
        .find(|(_, t)| t.prefab == "Experimental Weapon Locker")
        .unwrap();
    structures.retain(|s| s.template != template);
    let ewl_index = structures.len();
    for x in [1000.0, 1010.0] {
        structures.push(SpawnedStructure {
            template,
            prefab: ewl.prefab.clone(),
            asset_id: ewl.asset_id,
            structure_type: ewl.structure_type,
            position: [x, 100.0, 1000.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            spawnpoint: String::new(),
            deferred_until_door: None,
        });
    }
    let contents = sl_mapgen::fill_lockers(
        &sl_mapgen::locker_instances(&mapgen, &facility, &structures),
        &available,
        &mut dist_rng,
    );
    let floor = sl_mapgen::distribute_items(&mapgen, &facility, &available, &mut dist_rng);
    // The extracted chamber clips, and the collision groups they need this round.
    let animations = LockerAnimations::load(&root.join("world/locker_anim.json")).unwrap();
    session.set_locker_panels(LockerPanelSet::build(
        &mapgen,
        &facility,
        &structures,
        &animations,
    ));
    let names = door_names(&mapgen, &facility, &owners);
    assert!(
        names.values().any(|n| n.starts_with("CHECKPOINT")),
        "{names:?}"
    );
    let mut distribution = Distribution::new(structures, contents, names.clone());
    let in_rooms = distribution.add_room_lockers(
        &mapgen,
        &facility,
        &templates,
        &owners,
        &mut session,
        &mut world,
        &mut server,
        0.0,
    );
    let placed = distribution.spawn(
        &mapgen,
        &schema,
        &templates,
        floor,
        &mut session,
        &mut world,
        &mut server,
        0.0,
    );
    assert!(
        distribution.warnings.is_empty(),
        "{:?}",
        distribution.warnings
    );
    assert!(in_rooms.lockers > 0, "lockers built into rooms");
    assert!(placed.structures > 10 && placed.lockers > 5, "{placed:?}");
    assert!(placed.pickups > 50 && placed.waiting > 0, "{placed:?}");

    // `MicroHIDPedestal.ServerFillChambers` calls `ServerRegisterSerial`: the client needs the
    // serial before the pickup is taken so the equip RPC plays the pickup animation.
    let draw_sync = session
        .inventories()
        .unwrap()
        .microhids
        .template
        .as_ref()
        .unwrap()
        .draw_sync;
    let registered = session
        .inventories_mut()
        .unwrap()
        .take_outbox()
        .into_iter()
        .any(|o| {
            o.item_type == item::MICRO_HID
                && matches!(&o.effect,
                    sl_game::firearms::Effect::SerialRpc { payload, .. }
                        if payload.len() == 4 && payload[0] == draw_sync && payload[1] == 0)
        });
    assert!(
        registered,
        "the Micro-HID pedestal must register its serial for the pickup animation"
    );

    // A player with nothing in hand.
    let mut players = Players::new(
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    server.on_connected(1, 0.0);
    players
        .on_add_player(&mut world, &mut server, 1, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    session.set_role(
        1,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        0.0,
        &mut rng,
    );

    // An SCP pedestal: Checkpoints and ContainmentLevelTwo, both needed.
    let pedestal_permissions = permission::CHECKPOINTS | permission::CONTAINMENT_LEVEL_TWO;
    let lockers = session.lockers().ids();
    let (pedestal, item) = lockers
        .iter()
        .find_map(|&id| {
            let chambers = session.lockers().chambers(id);
            (chambers.len() == 1
                && chambers[0].0 == pedestal_permissions
                && !chambers[0].2.is_empty())
            .then(|| (id, chambers[0].2[0]))
        })
        .expect("a filled SCP pedestal");
    assert!(
        locked(&world, &templates, item),
        "pedestal items start locked"
    );
    let at = session.lockers().chamber_point(pedestal, 0).unwrap();
    session.teleport(1, at, &mut server, 1.0);
    // Too far, then without a keycard.
    session.teleport(1, [at[0] + 10.0, at[1], at[2]], &mut server, 1.0);
    let far = session.locker_interact(1, pedestal, 0, &mut world, &mut server, 1.0);
    assert_eq!(far, LockerInteraction::Ignored);
    session.teleport(1, at, &mut server, 1.0);
    let here = session.role(1).unwrap().position;
    assert!(
        (0..3).all(|k| (here[k] - at[k]).abs() < 0.1),
        "{here:?} {at:?}"
    );
    let denied = session.locker_interact(1, pedestal, 0, &mut world, &mut server, 1.0);
    assert_eq!(denied, LockerInteraction::Denied);
    assert!(locked(&world, &templates, item));
    // A scientist keycard lacks ContainmentLevelTwo; the O5 card has everything.
    let mut o5_serial = 0;
    for (card, opens) in [(item::KEYCARD_SCIENTIST, false), (item::KEYCARD_O5, true)] {
        let serial = session
            .inventories_mut()
            .unwrap()
            .give(1, card, 1, &players, &mut world, &mut server, 2.0)
            .unwrap();
        if opens {
            o5_serial = serial;
        }
        select(&mut session, serial, &players, &mut world);
        session.inventories_mut().unwrap().take_outbox();
        let result = session.locker_interact(1, pedestal, 0, &mut world, &mut server, 3.0);
        assert_eq!(
            matches!(result, LockerInteraction::Toggled { open: true, .. }),
            opens,
            "card {card}: {result:?}"
        );
        assert!(
            session
                .inventories_mut()
                .unwrap()
                .take_outbox()
                .iter()
                .any(|message| {
                    message.serial == serial
                        && matches!(&message.effect,
                sl_game::firearms::Effect::Rpc { payload, .. }
                    if payload == &[sl_game::keycards::autosync::ON_KEYCARD_USED, u8::from(opens)])
                }),
            "the selected keycard receives the locker result"
        );
    }
    assert!(
        !locked(&world, &templates, item),
        "opening unlocks the item"
    );
    // The flap animates: its collision group advances with the clip and the chamber's interact
    // point rides the moving collider instead of staying at the authored closed pose.
    let group = session
        .lockers()
        .panel_group(pedestal, 0)
        .expect("the pedestal chamber is animated");
    let closed_point = session.lockers().chamber_point(pedestal, 0).unwrap();
    // The Animator's first update after `isOpen` changes still shows the source state (Unity's
    // transition only starts on the next frame), so feed one real tick before the large step.
    session.lockers_mut().update(1.0 / 120.0);
    session.lockers_mut().update(0.4);
    let progress = session
        .lockers()
        .physics_states()
        .into_iter()
        .find(|(g, _)| *g == group)
        .map(|(_, p)| p)
        .expect("the chamber's progress");
    assert!(
        (0.0..1.0).contains(&progress),
        "half-way progress {progress}"
    );
    let moving = session.lockers().chamber_point(pedestal, 0).unwrap();
    // 15.0 pedestals: the interactable sits on the Door object at the hinge
    // (`VerificationOffset` 0), so its point does not ride the swing the way the
    // 14.2.9 Cube.001 point did; the flap's collision panel still advances with
    // `progress` above. The riding case is asserted on the medkit below.
    assert!(
        (0..3).all(|k| (moving[k] - closed_point[k]).abs() < 1e-3),
        "the pedestal hinge point stays put: {closed_point:?} -> {moving:?}"
    );
    session.lockers_mut().update(2.0);
    let progress = session
        .lockers()
        .physics_states()
        .into_iter()
        .find(|(g, _)| *g == group)
        .map(|(_, p)| p)
        .expect("the chamber's progress");
    assert!(
        (progress - 1.0).abs() < 1e-6,
        "fully open progress {progress}"
    );
    // `Inventories::can_collect` is the gate between an unlocked pickup and the inventory. Its
    // hand-written list of supported SCP items omitted SCP-268 and most other pedestal loot, so a
    // pedestal opened, its pickup unlocked, and every search was cancelled without a message.
    let pedestal_loot: Vec<i32> = mapgen
        .structures
        .templates
        .iter()
        .filter(|t| t.script == "MapGeneration.Distributors.PedestalScpLocker")
        .filter_map(|t| t.locker.as_ref())
        .flat_map(|locker| locker.loot.iter().map(|loot| loot.item))
        .collect();
    assert!(
        pedestal_loot.contains(&item::SCP268),
        "the pedestal templates no longer include SCP-268: {pedestal_loot:?}"
    );
    for item_type in pedestal_loot {
        assert!(
            session.inventories().unwrap().can_collect(1, item_type),
            "SCP item {item_type} from a pedestal cannot be collected"
        );
    }
    assert_eq!(session.lockers().opened(&world, pedestal), Some(1));
    // The door is still moving; then it closes, and the item stays unlocked.
    let busy = session.locker_interact(1, pedestal, 0, &mut world, &mut server, 3.2);
    assert_eq!(busy, LockerInteraction::Ignored);
    let closed = session.locker_interact(1, pedestal, 0, &mut world, &mut server, 10.0);
    assert!(matches!(
        closed,
        LockerInteraction::Toggled { open: false, .. }
    ));
    assert_eq!(session.lockers().opened(&world, pedestal), Some(0));
    assert!(!locked(&world, &templates, item));
    // Closing runs the clip back: the flap and its interact point return to the closed pose.
    session.lockers_mut().update(1.0 / 120.0);
    session.lockers_mut().update(2.0);
    let progress = session
        .lockers()
        .physics_states()
        .into_iter()
        .find(|(g, _)| *g == group)
        .map(|(_, p)| p)
        .expect("the chamber's progress");
    assert!(progress.abs() < 1e-6, "closed progress {progress}");
    let back = session.lockers().chamber_point(pedestal, 0).unwrap();
    assert!(
        (0..3)
            .map(|k| (back[k] - closed_point[k]).abs())
            .all(|d| d < 1e-4),
        "the interact point returned to {back:?}, closed pose {closed_point:?}"
    );

    // Both items use overrides on the same PrecisionLockerChamber, not separate prefabs.
    let mut item_types = Vec::new();
    let dt = 1.0 / 120.0;
    for (index, start) in [(ewl_index, 10.0), (ewl_index + 1, 20.0)] {
        let id = session
            .lockers()
            .net_id(LockerRef::Structure(index))
            .unwrap();
        let at = session.lockers().chamber_point(id, 0).unwrap();
        select(&mut session, 0, &players, &mut world);
        session.teleport(1, at, &mut server, start);
        assert_eq!(
            session.locker_interact(1, id, 0, &mut world, &mut server, start),
            LockerInteraction::Denied
        );
        select(&mut session, o5_serial, &players, &mut world);
        assert!(session.lockers().chambers(id)[0].2.is_empty());
        let first = session.locker_interact(1, id, 0, &mut world, &mut server, start + 0.1);
        let LockerInteraction::Toggled {
            open: true, spawn, ..
        } = first
        else {
            panic!("{first:?}");
        };
        let [expected] = spawn.as_slice() else {
            panic!("expected one item per EWL, got {spawn:?}");
        };
        item_types.push(expected.item_type);
        let ids = session.lockers().chambers(id)[0].2.clone();
        assert_eq!(ids.len(), 1);
        let view = session
            .pickup_views(&world)
            .into_iter()
            .find(|p| p.net_id == ids[0])
            .unwrap();
        assert_eq!(view.item_type, expected.item_type);
        assert_eq!(view.position, expected.position);
        assert!(!view.locked);
        let chamber = &ewl.locker.as_ref().unwrap().chambers[0];
        let spawnpoint = &chamber
            .spawnpoint_overrides
            .iter()
            .find(|o| o.items.contains(&view.item_type))
            .unwrap()
            .spawnpoint;
        let origin = world.get(id).unwrap().position;
        assert_eq!(
            view.position,
            std::array::from_fn(|i| origin[i] + spawnpoint.local_position[i])
        );
        let object = world.get(view.net_id).unwrap();
        let spawn_waypoint = object
            .components
            .iter()
            .find_map(|component| {
                let list = component.state().lists.first()?;
                (list.items().len() >= 11).then(|| list.items()[1][0])
            })
            .expect("pickup spawn physics snapshot");
        assert_eq!(
            spawn_waypoint,
            ordinary_waypoints.relative(view.position).waypoint,
            "the pickup spawns using the ordinary waypoint before the locker assignment"
        );
        let ordinary = session
            .pickup_views(&world)
            .into_iter()
            .find(|p| p.net_id != view.net_id)
            .expect("an ordinary pickup");
        let advance = |session: &mut Session,
                       world: &mut World,
                       server: &mut MirrorServer,
                       first: usize,
                       last: usize,
                       at: f64| {
            for frame in first..=last {
                let now = at + frame as f64 * dt;
                session.update_with_simulation(&players, world, server, &[], now, now, dt);
            }
        };
        let closed_door = session.lockers().pickup_waypoint_pose(id, 0).unwrap();
        let closed_item = sl_physics::math::Affine::from_pose(
            view.position,
            world.get(view.net_id).unwrap().rotation,
        );
        advance(&mut session, &mut world, &mut server, 1, 96, start + 0.1);
        let still_door = session.lockers().pickup_waypoint_pose(id, 0).unwrap();
        let still_item = world.get(view.net_id).unwrap();
        assert_eq!(
            still_door, closed_door,
            "Oracle: central door is stationary at 0.8 s"
        );
        assert_eq!(
            still_item.position, view.position,
            "pickup is stationary before the central door moves"
        );
        assert_eq!(
            sl_physics::math::Affine::from_pose(still_item.position, still_item.rotation),
            closed_item,
            "pickup rotation is stationary before the central door moves"
        );
        advance(&mut session, &mut world, &mut server, 97, 150, start + 0.1);
        let moving_door = session.lockers().pickup_waypoint_pose(id, 0).unwrap();
        let moving_item = world.get(view.net_id).unwrap();
        let expected_item = moving_door
            .then(&closed_door.inverse().unwrap())
            .then(&closed_item);
        assert_ne!(
            moving_door, closed_door,
            "Oracle: central door has moved by 1.25 s"
        );
        for i in 0..3 {
            assert!(
                (moving_item.position[i] - expected_item.0[i][3]).abs() < 0.002,
                "pickup must retain its position relative to the door"
            );
        }
        let expected_rotation = sl_physics::math::q_from_affine(&expected_item);
        let dot = moving_item
            .rotation
            .iter()
            .zip(expected_rotation)
            .map(|(a, b)| a * b)
            .sum::<f32>()
            .abs();
        assert!(
            dot > 0.99999,
            "pickup must retain its rotation relative to the door: {dot}"
        );
        assert_eq!(
            world.get(ordinary.net_id).unwrap().position,
            ordinary.position
        );
        assert_eq!(
            session.locker_interact(1, id, 0, &mut world, &mut server, start + 0.6),
            LockerInteraction::Ignored
        );
        advance(&mut session, &mut world, &mut server, 151, 394, start + 0.1);
        let settled = world.get(view.net_id).unwrap().position;
        advance(&mut session, &mut world, &mut server, 395, 395, start + 0.1);
        assert_eq!(world.get(view.net_id).unwrap().position, settled);
        for (offset, open) in [(3.4, false), (6.7, true)] {
            let now = start + offset;
            let point = session.lockers().chamber_point(id, 0).unwrap();
            session.teleport(1, point, &mut server, now);
            let toggled = session.locker_interact(1, id, 0, &mut world, &mut server, now);
            assert!(
                matches!(toggled, LockerInteraction::Toggled { open: state, unlock, spawn, .. } if state == open && unlock.is_empty() && spawn.is_empty())
            );
            assert_eq!(session.lockers().opened(&world, id), Some(u16::from(open)));
            assert_eq!(session.lockers().chambers(id)[0].2, ids);
            advance(&mut session, &mut world, &mut server, 1, 391, now);
        }
    }
    item_types.sort_unstable();
    assert_eq!(item_types, [item::PARTICLE_DISRUPTOR, item::JAILBIRD]);

    // A chamber without permissions (a wall medkit's door) opens with an empty hand.
    let (medkit, chamber) = lockers
        .iter()
        .find_map(|&id| {
            session
                .lockers()
                .chambers(id)
                .iter()
                .position(|c| c.0 == 0 && c.1)
                .map(|c| (id, c as u8))
        })
        .expect("a chamber anyone can open");
    select(&mut session, 0, &players, &mut world);
    let at = session.lockers().chamber_point(medkit, chamber).unwrap();
    session.teleport(1, at, &mut server, 31.0);
    let opened = session.locker_interact(1, medkit, chamber, &mut world, &mut server, 31.0);
    assert!(
        matches!(opened, LockerInteraction::Toggled { open: true, .. }),
        "{opened:?}"
    );
    // The medkit's interact point (`Cube.001`, offset from the hinge) rides the
    // opening flap instead of staying at the authored closed pose.
    session.lockers_mut().update(1.0 / 120.0);
    session.lockers_mut().update(0.4);
    let riding = session.lockers().chamber_point(medkit, chamber).unwrap();
    assert!(
        (0..3).map(|k| (riding[k] - at[k]).powi(2)).sum::<f32>() > 1e-4,
        "the medkit interact point must ride the opening flap: {at:?} -> {riding:?}"
    );

    // Opening every named door spawns everything that waited for one.
    let before = world.objects().count();
    let mut spawned = 0;
    for &door in names.keys() {
        let s = distribution.on_door_opened(
            door,
            &mapgen,
            &schema,
            &templates,
            &mut session,
            &mut world,
            &mut server,
            32.0,
        );
        spawned += s.pickups + s.structures;
    }
    assert!(
        distribution.warnings.is_empty(),
        "{:?}",
        distribution.warnings
    );
    assert!(spawned > 0 && world.objects().count() > before);
    // A door opens only once for the distributors.
    let again: usize = names
        .keys()
        .map(|&door| {
            let s = distribution.on_door_opened(
                door,
                &mapgen,
                &schema,
                &templates,
                &mut session,
                &mut world,
                &mut server,
                13.0,
            );
            s.pickups + s.structures
        })
        .sum();
    assert_eq!(again, 0);
}
