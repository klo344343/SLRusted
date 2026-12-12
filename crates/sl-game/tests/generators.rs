use std::{path::Path, sync::Arc};

use mirror_proto::NetworkReader;
use sl_game::{
    doors::Interactor,
    generators::{Generators, Interaction},
    objectives::HubFootprint,
    objects::instantiate,
    roles::role,
};
use sl_net::{MirrorServer, ServerConfig, world::World};
use sl_proto::{Schema, Templates};

fn generator_sync_time(world: &World, template: &sl_proto::ObjectTemplate, net_id: u32) -> i16 {
    let behavior = template
        .behaviours
        .iter()
        .find(|b| b.script == "MapGeneration.Distributors.Scp079Generator")
        .unwrap();
    let component = template.behaviour_index(behavior.script.as_str()).unwrap();
    let index = behavior.sync_var_index("_syncTime").unwrap();
    NetworkReader::new(
        world.get(net_id).unwrap().components[component]
            .state()
            .sync_vars
            .get(index),
    )
    .read_i16()
    .unwrap()
}

#[test]
fn generator_native_collider_sequence_unlocks_opens_and_engages() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let schema_path = root.join("schema/schema.json");
    let identities_path = root.join("world/identities.json");
    if !schema_path.exists() || !identities_path.exists() {
        return;
    }
    let schema = Arc::new(Schema::load(&schema_path).unwrap());
    let templates = Templates::load(&schema, &identities_path).unwrap();
    let template = templates
        .prefabs
        .values()
        .find(|t| {
            t.behaviours
                .iter()
                .any(|b| b.script == "MapGeneration.Distributors.Scp079Generator")
        })
        .expect("identities.json must contain the generator prefab");
    let position = [0.0; 3];
    let rotation = [0.0, 0.0, 0.0, 1.0];
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let net_id = world.spawn(&mut server, instantiate(template), None, 0.0);
    let mut generators = Generators::default();
    assert!(generators.add(net_id, template, position, rotation, 0.0));

    let point = |id: u8| {
        template
            .colliders
            .iter()
            .find(|c| c.collider_id == id)
            .unwrap()
            .point
    };
    let gen_settings = &template
        .behaviours
        .iter()
        .find(|b| b.script == "MapGeneration.Distributors.Scp079Generator")
        .unwrap()
        .settings;
    let required_permission = gen_settings["_requiredPermission"].as_u64().unwrap() as u16;
    // Prefab timings (15.0: door toggle cooldown 3 s, lever delay 0.4 s); the
    // timeline below is anchored to them instead of the 14.2.9 values.
    let door_cooldown = gen_settings["_doorToggleCooldownTime"].as_f64().unwrap();
    let lever_delay = gen_settings["_leverDelay"].as_f64().unwrap();
    let interactor = |id: u8| Interactor {
        position: point(id),
        alive: true,
        permissions: required_permission,
        bypass: false,
    };
    let denied = Interactor {
        permissions: 0,
        ..interactor(sl_game::generators::collider::DOOR)
    };
    let (result, feedback) = generators.interact_with_feedback(
        net_id,
        sl_game::generators::collider::DOOR,
        denied,
        false,
        4,
        HubFootprint::new("D-9341", role::CLASS_D),
        0.1,
        &mut world,
        &mut server,
    );
    assert_eq!(result, Interaction::Denied(net_id));
    assert!(
        feedback
            .is_some_and(|feedback| !feedback.success && feedback.required == required_permission)
    );
    let (result, feedback) = generators.interact_with_feedback(
        net_id,
        sl_game::generators::collider::DOOR,
        denied,
        false,
        4,
        HubFootprint::new("D-9341", role::CLASS_D),
        0.2,
        &mut world,
        &mut server,
    );
    assert_eq!(result, Interaction::Ignored);
    assert!(feedback.is_none());
    let (result, feedback) = generators.interact_with_feedback(
        net_id,
        sl_game::generators::collider::DOOR,
        interactor(sl_game::generators::collider::DOOR),
        false,
        4,
        HubFootprint::new("D-9341", role::CLASS_D),
        1.0,
        &mut world,
        &mut server,
    );
    assert_eq!(result, Interaction::Changed(net_id));
    assert!(
        feedback
            .is_some_and(|feedback| feedback.success && feedback.required == required_permission)
    );
    assert_eq!(
        generators.interact(
            net_id,
            sl_game::generators::collider::DOOR,
            interactor(sl_game::generators::collider::DOOR),
            false,
            4,
            HubFootprint::new("D-9341", role::CLASS_D),
            1.2,
            &mut world,
            &mut server,
        ),
        Interaction::Changed(net_id),
    );
    // The switch is gated by the door-toggle cooldown from the toggle at 1.2.
    let t_switch = 1.2 + door_cooldown + 0.1;
    assert_eq!(
        generators.interact(
            net_id,
            sl_game::generators::collider::SWITCH,
            interactor(sl_game::generators::collider::SWITCH),
            false,
            4,
            HubFootprint::new("D-9341", role::CLASS_D),
            t_switch,
            &mut world,
            &mut server,
        ),
        Interaction::Changed(net_id),
    );
    let t_update = t_switch + 2.8;
    assert!(generators.update(&mut world, t_update).is_empty());
    assert_eq!(
        generator_sync_time(&world, template, net_id),
        125,
        "SyncTime is published before progress advances"
    );
    let t_off = (t_update + 0.1).max(t_switch + door_cooldown + 0.1);
    assert_eq!(
        generators.interact(
            net_id,
            sl_game::generators::collider::SWITCH,
            interactor(sl_game::generators::collider::SWITCH),
            false,
            4,
            HubFootprint::new("D-9341", role::CLASS_D),
            t_off,
            &mut world,
            &mut server,
        ),
        Interaction::Changed(net_id),
    );
    assert!(generators.update(&mut world, t_off + 1.0).is_empty());
    assert_eq!(
        generator_sync_time(&world, template, net_id),
        122,
        "deactivation decays partial progress"
    );
    let t_on = t_off + door_cooldown + 0.1;
    assert_eq!(
        generators.interact(
            net_id,
            sl_game::generators::collider::SWITCH,
            interactor(sl_game::generators::collider::SWITCH),
            false,
            4,
            HubFootprint::new("D-9341", role::CLASS_D),
            t_on,
            &mut world,
            &mut server,
        ),
        Interaction::Changed(net_id),
    );
    assert!(
        generators
            .update(&mut world, t_on + lever_delay - 0.1)
            .is_empty()
    );
    assert_eq!(
        generator_sync_time(&world, template, net_id),
        123,
        "partial progress decays during the lever delay"
    );
    assert!(
        generators
            .update(&mut world, t_on + lever_delay + 0.1)
            .is_empty()
    );
    assert!(
        generators
            .update(&mut world, t_on + lever_delay + 125.2)
            .is_empty()
    );
    let t_engaged = t_on + lever_delay + 125.4;
    let engaged = generators.update(&mut world, t_engaged);
    assert_eq!(engaged.len(), 1);
    assert_eq!(engaged[0].net_id, net_id);
    assert_eq!(
        engaged[0].actor,
        Some((4, HubFootprint::new("D-9341", role::CLASS_D)))
    );

    let admin_case = world.spawn(&mut server, instantiate(template), None, t_engaged + 0.2);
    assert!(generators.add(admin_case, template, position, rotation, t_engaged + 0.2));
    let (result, feedback) = generators.interact_with_feedback(
        admin_case,
        sl_game::generators::collider::DOOR,
        Interactor {
            bypass: true,
            ..denied
        },
        false,
        4,
        HubFootprint::new("D-9341", role::CLASS_D),
        t_engaged + 0.3,
        &mut world,
        &mut server,
    );
    assert_eq!(result, Interaction::Changed(admin_case));
    assert!(feedback.is_none(), "admin bypass uses no keycard callback");
}
