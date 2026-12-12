//! Workstation registration and server state transitions from extracted identities.

use std::path::Path;
use std::sync::Arc;

use mirror_proto::NetworkWriter;
use sl_game::objects::instantiate;
use sl_game::session::workstations::Workstations;
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_proto::{ObjectTemplate, Schema, Templates};

#[test]
fn extracted_workstation_activates_and_expires_with_native_distance() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let schema_path = root.join("schema/schema.json");
    let identities_path = root.join("world/identities.json");
    if !schema_path.exists() || !identities_path.exists() {
        eprintln!("skipped: extracted schema/identities missing");
        return;
    }
    let schema = Arc::new(Schema::load(&schema_path).unwrap());
    let templates = Templates::load(&schema, &identities_path).unwrap();
    let template = templates
        .nested
        .values()
        .find(|t| {
            t.behaviours.iter().any(|b| {
                b.script == "InventorySystem.Items.Firearms.Attachments.WorkstationController"
            })
        })
        .expect("identities.json has no WorkstationController; regenerate identities");
    let behavior = template
        .behaviours
        .iter()
        .find(|b| b.script == "InventorySystem.Items.Firearms.Attachments.WorkstationController")
        .unwrap();
    let activation = behavior
        .settings
        .get("activate_collider_id")
        .and_then(serde_json::Value::as_u64)
        .expect("regenerate identities to extract WorkstationController.ActivateCollider");
    let collider = template
        .colliders
        .iter()
        .find(|c| {
            c.collider_id as u64 == activation
                && c.target
                    .as_ref()
                    .is_some_and(|t| t.script == behavior.script)
        })
        .expect("regenerate identities: workstation activation collider is missing");

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let net_id = world.spawn(&mut server, instantiate(template), None, 0.0);
    let mut stations = Workstations::default();
    assert!(stations.add(net_id, template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]));
    let mut command = NetworkWriter::new();
    command.write_u32(net_id).write_u8(activation as u8);
    assert!(stations.interact(&mut world, command.as_bytes(), collider.point, true, 10.0));
    assert_eq!(status(&world, template, net_id), 1); // PoweringUp

    stations.update(&schema, &mut world, 10.9, &[]);
    assert_eq!(status(&world, template, net_id), 1);
    stations.update(&schema, &mut world, 11.01, &[]);
    assert_eq!(status(&world, template, net_id), 3); // Online
    assert!(stations.any_online_near([2.399, 0.0, 0.0]));
    assert!(!stations.any_online_near([2.4, 0.0, 0.0]));

    stations.update(&schema, &mut world, 41.11, &[collider.point]);
    assert_eq!(status(&world, template, net_id), 2); // PoweringDown
    stations.update(&schema, &mut world, 43.62, &[]);
    assert_eq!(status(&world, template, net_id), 0); // Offline
}

fn status(world: &World, template: &ObjectTemplate, net_id: u32) -> u8 {
    let component = template
        .behaviour_index("InventorySystem.Items.Firearms.Attachments.WorkstationController")
        .unwrap();
    let syncvar = template.behaviours[component]
        .sync_var_index("Status")
        .unwrap();
    world.get(net_id).unwrap().components[component]
        .state()
        .sync_vars
        .get(syncvar)[0]
}
