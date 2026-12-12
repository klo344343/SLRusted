//! Room light replication and Coffee's per-player lifetime limit.
use std::{path::Path, sync::Arc};

use mirror_proto::component::{ComponentState, SyncVars};
use serde_json::json;
use sl_game::{facility::FacilityObjects, objects};
use sl_net::{MirrorServer, ServerConfig, world::World};
use sl_proto::{ObjectTemplate, Schema, Templates};

fn fixture() -> Option<(Arc<Schema>, ObjectTemplate)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !root.join("schema/schema.json").exists() || !root.join("world/identities.json").exists() {
        return None;
    }
    let schema = Arc::new(Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates = Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let light = templates
        .prefabs
        .values()
        .chain(templates.nested.values())
        .find(|t| t.behaviour_index("RoomLightController").is_some())
        .expect("regenerate identities.json with RoomLightController")
        .clone();
    Some((schema, light))
}

fn enabled(world: &World, id: u32, t: &ObjectTemplate) -> bool {
    let b = t.behaviour_index("RoomLightController").unwrap();
    let i = t.behaviours[b].sync_var_index("LightsEnabled").unwrap();
    world.get(id).unwrap().components[b]
        .state()
        .sync_vars
        .get(i)
        == [1]
}

#[test]
fn room_blackout_restores_lights_and_replaces_the_previous_timer() {
    let Some((schema, template)) = fixture() else {
        return;
    };
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut objects = FacilityObjects::default();
    let mut ids = Vec::new();
    for room in 0..2 {
        let id = world.spawn(&mut server, objects::instantiate(&template), None, 0.0);
        objects.add(
            id,
            &template,
            [0.0; 3],
            [0.0, 0.0, 0.0, 1.0],
            Some(room),
            &schema,
            &mut world,
        );
        ids.push(id);
        assert!(enabled(&world, id, &template));
    }
    assert_eq!(objects.blackout(&schema, &mut world, Some(0), 5.0), 1);
    assert!(!enabled(&world, ids[0], &template));
    assert!(enabled(&world, ids[1], &template));
    objects.update(&schema, &mut world, 4.0);
    objects.blackout(&schema, &mut world, Some(0), 3.0);
    objects.update(&schema, &mut world, 1.0);
    assert!(!enabled(&world, ids[0], &template));
    objects.update(&schema, &mut world, 2.0);
    assert!(enabled(&world, ids[0], &template));
    assert_eq!(objects.blackout(&schema, &mut world, None, f32::NAN), 0);
    assert_eq!(objects.blackout(&schema, &mut world, None, 10.0), 2);
    assert_eq!(objects.blackout(&schema, &mut world, None, 0.0), 2);
    assert!(ids.iter().all(|id| enabled(&world, *id, &template)));
}

/// SCP-2176 shatter in a room whose light state is already changed (here: a
/// 5 s blackout is running, so `LightsEnabled` is already false). The native
/// shatter picks the flicker duration from each controller's current
/// `LightsEnabled` (`Scp2176Projectile.ServerShatter`: full lockdown
/// duration when enabled, the 0.1 s disable time when not), and the flicker
/// restore then sets the lights back on unconditionally
/// (`RoomLightController.Update`) — truncating the pre-existing blackout.
/// The neighbouring still-enabled room takes the full duration instead.
#[test]
fn scp2176_shatter_flicker_restores_already_disabled_lights_after_disable_time() {
    let Some((schema, template)) = fixture() else {
        return;
    };
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut objects = FacilityObjects::default();
    let mut ids = Vec::new();
    for room in 0..2 {
        let id = world.spawn(&mut server, objects::instantiate(&template), None, 0.0);
        objects.add(
            id,
            &template,
            [0.0; 3],
            [0.0, 0.0, 0.0, 1.0],
            Some(room),
            &schema,
            &mut world,
        );
        ids.push(id);
    }
    assert_eq!(objects.blackout(&schema, &mut world, Some(0), 5.0), 1);
    assert!(!enabled(&world, ids[0], &template));
    assert!(enabled(&world, ids[1], &template));

    // The shatter's per-room flicker calls: 13 s is the extracted
    // `LockdownDuration`, 0.1 s the native disabled-branch disable time.
    assert_eq!(
        objects.flicker_room_lights(&schema, &mut world, 0, 13.0, 0.1),
        1
    );
    assert_eq!(
        objects.flicker_room_lights(&schema, &mut world, 1, 13.0, 0.1),
        1
    );

    // Not instant: both rooms stay dark inside the disable window.
    objects.update(&schema, &mut world, 0.05);
    assert!(!enabled(&world, ids[0], &template));
    assert!(!enabled(&world, ids[1], &template));

    // Past 0.1 s the already-disabled room is back on, truncating its 5 s
    // blackout; the enabled room keeps flickering for the full duration.
    objects.update(&schema, &mut world, 0.06);
    assert!(enabled(&world, ids[0], &template));
    assert!(!enabled(&world, ids[1], &template));

    objects.update(&schema, &mut world, 13.0);
    assert!(enabled(&world, ids[1], &template));
}

#[test]
fn coffee_limits_players_across_cups_and_resets_on_role_change() {
    let Some((schema, mut template)) = fixture() else {
        return;
    };
    // An original test fixture: Coffee has no active prefab in the extracted map.
    let mut coffee = template.behaviours.remove(0);
    coffee.script = "Coffee".into();
    coffee.sync_vars = vec![("IsConsumed".into(), "System.Boolean".into())];
    coffee.state = ComponentState::new(SyncVars::new(vec![1], vec![vec![0]]), 0);
    coffee.settings.insert(
        "heal_curve".into(),
        json!({"keys":[],"pre_infinity":2,"post_infinity":2}),
    );
    template.behaviours = vec![coffee];
    template.colliders = serde_json::from_value(
        json!([{"collider_id":0,"point":[0,0,0],"target":{"script":"Coffee","object":"Coffee"}}]),
    )
    .unwrap();
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut objects = FacilityObjects::default();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let id = world.spawn(&mut server, objects::instantiate(&template), None, 0.0);
        objects.add(
            id,
            &template,
            [0.0; 3],
            [0.0, 0.0, 0.0, 1.0],
            None,
            &schema,
            &mut world,
        );
        ids.push(id);
    }
    assert!(
        objects
            .drink(&schema, &mut world, 1, ids[0], 0, [f32::NAN; 3])
            .is_none()
    );
    assert!(
        objects
            .drink(&schema, &mut world, 1, ids[0], 0, [100.0; 3])
            .is_none()
    );
    assert!(
        objects
            .drink(&schema, &mut world, 1, ids[0], 1, [0.0; 3])
            .is_none()
    );
    assert!(
        objects
            .drink(&schema, &mut world, 1, ids[0], 0, [0.0; 3])
            .is_some()
    );
    assert!(
        objects
            .drink(&schema, &mut world, 1, ids[1], 0, [0.0; 3])
            .is_none()
    );
    assert!(
        objects
            .drink(&schema, &mut world, 2, ids[0], 0, [0.0; 3])
            .is_some()
    );
    objects.forget(1);
    assert!(
        objects
            .drink(&schema, &mut world, 1, ids[1], 0, [0.0; 3])
            .is_some()
    );
}
