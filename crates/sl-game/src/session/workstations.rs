//! Session integration for map `WorkstationController` instances.

use std::collections::HashMap;

use mirror_proto::NetworkReader;
use serde_json::json;
use sl_net::world::World;
use sl_proto::{ObjectTemplate, Schema};

use crate::inventory::Inventories;
use crate::objects::set_sync_var;
use crate::workstations::{Status, Workstation};
use sl_net::ConnectionId;

const SCRIPT: &str = "InventorySystem.Items.Firearms.Attachments.WorkstationController";
const STANDBY_DISTANCE: f32 = 2.4;
const MAX_DISTANCE: f32 = 2.42 * 1.4;

struct Instance {
    net_id: u32,
    template: ObjectTemplate,
    component: usize,
    position: [f32; 3],
    rotation: [f32; 4],
    activate_collider: u8,
    state: Workstation,
}

#[derive(Default)]
pub struct Workstations {
    instances: HashMap<u32, Instance>,
}

impl Workstations {
    pub fn handles(&self, net_id: u32) -> bool {
        self.instances.contains_key(&net_id)
    }
    pub fn add(
        &mut self,
        net_id: u32,
        template: &ObjectTemplate,
        position: [f32; 3],
        rotation: [f32; 4],
    ) -> bool {
        let Some(component) = template.behaviour_index(SCRIPT) else {
            return false;
        };
        let behavior = &template.behaviours[component];
        let Some(collider) = behavior
            .settings
            .get("activate_collider_id")
            .and_then(serde_json::Value::as_u64)
        else {
            return false;
        };
        let Ok(activate_collider) = u8::try_from(collider) else {
            return false;
        };
        self.instances.insert(
            net_id,
            Instance {
                net_id,
                template: template.clone(),
                component,
                position,
                rotation,
                activate_collider,
                state: Workstation::default(),
            },
        );
        true
    }

    /// `InteractionCoordinator.CmdServerInteract`.
    pub fn interact(
        &mut self,
        world: &mut World,
        payload: &[u8],
        player_position: [f32; 3],
        alive: bool,
        now: f64,
    ) -> bool {
        let mut reader = NetworkReader::new(payload);
        let (Ok(net_id), Ok(collider_id)) = (reader.read_u32(), reader.read_u8()) else {
            return false;
        };
        if reader.remaining() != 0 {
            return false;
        }
        let Some(instance) = self.instances.get_mut(&net_id) else {
            return true;
        };
        if !alive || !player_position.iter().all(|v| v.is_finite()) {
            return true;
        }
        let Some(collider) = instance.template.colliders.iter().find(|c| {
            c.collider_id == collider_id
                && c.target.as_ref().is_some_and(|t| {
                    t.script == SCRIPT
                        && instance.template.behaviours.iter().any(|b| {
                            b.script == t.script
                                && b.path.rsplit('/').next() == Some(t.object.as_str())
                        })
                })
        }) else {
            return true;
        };
        let offset = crate::geometry::rotate(instance.rotation, collider.point);
        let distance: f32 = (0..3)
            .map(|i| {
                let delta = player_position[i] - instance.position[i] - offset[i];
                delta * delta
            })
            .sum();
        if distance.sqrt() > MAX_DISTANCE {
            return true;
        }
        let changed = instance
            .state
            .activate(collider_id == instance.activate_collider, now);
        if changed {
            Self::write_status(world, instance, Status::PoweringUp);
        }
        true
    }

    pub fn update(
        &mut self,
        schema: &Schema,
        world: &mut World,
        now: f64,
        alive_positions: &[[f32; 3]],
    ) {
        for (net_id, instance) in &mut self.instances {
            let pos = instance.position;
            let nearby = alive_positions.iter().any(|p| {
                (p[0] - pos[0]).abs() < STANDBY_DISTANCE
                    && (p[1] - pos[1]).abs() < STANDBY_DISTANCE
                    && (p[2] - pos[2]).abs() < STANDBY_DISTANCE
            });
            if let Some(status) = instance.state.update(now, nearby)
                && let Some(object) = world.get_mut(*net_id)
            {
                let _ = set_sync_var(
                    schema,
                    &instance.template,
                    object,
                    SCRIPT,
                    "Status",
                    json!(status as u8),
                );
            }
        }
    }

    /// `AttachmentsServerHandler.AnyWorkstationsNearby`: any online station within axis bounds.
    pub fn any_online_near(&self, position: [f32; 3]) -> bool {
        self.instances.values().any(|instance| {
            instance.state.status == Status::Online
                && (0..3)
                    .all(|axis| (position[axis] - instance.position[axis]).abs() < STANDBY_DISTANCE)
        })
    }

    pub fn attachment_change(
        &self,
        conn: ConnectionId,
        payload: &[u8],
        position: [f32; 3],
        inventories: &mut Inventories,
    ) -> bool {
        let mut reader = NetworkReader::new(payload);
        let (Ok(serial), Ok(code)) = (reader.read_u16(), reader.read_u32()) else {
            return false;
        };
        if reader.remaining() != 0 {
            return false;
        }
        if !self.any_online_near(position) {
            return true;
        }
        let _ = inventories.on_workstation_attachment_change(conn, serial, code);
        true
    }

    fn write_status(world: &mut World, instance: &Instance, status: Status) {
        // Activation is initialized before the next network update; schema is not needed for a byte SyncVar.
        let Some(object) = world.get_mut(instance.net_id) else {
            return;
        };
        let i = instance.template.behaviours[instance.component].sync_var_index("Status");
        if let Some(i) = i {
            object.components[instance.component]
                .state_mut()
                .sync_vars
                .set(i, vec![status as u8]);
        }
    }
}

impl super::Session {
    pub fn add_workstation(
        &mut self,
        net_id: u32,
        template: &ObjectTemplate,
        position: [f32; 3],
        rotation: [f32; 4],
    ) {
        self.workstations.add(net_id, template, position, rotation);
    }

    pub fn update_workstations(&mut self, world: &mut World, now: f64) {
        let positions: Vec<_> = self
            .roles
            .values()
            .filter(|r| r.is_alive())
            .map(|r| r.position)
            .filter(|p| p.iter().all(|v| v.is_finite()))
            .collect();
        self.workstations
            .update(&self.schema, world, now, &positions);
    }

    pub fn on_workstation_interact(
        &mut self,
        conn: ConnectionId,
        world: &mut World,
        payload: &[u8],
        now: f64,
    ) -> bool {
        if payload.len() != 5 {
            return false;
        }
        if !self.can_interact(conn) {
            return true;
        }
        let position = self.roles.get(&conn).map_or([f32::NAN; 3], |r| r.position);
        self.workstations
            .interact(world, payload, position, true, now)
    }

    pub fn workstation_handles(&self, net_id: u32) -> bool {
        self.workstations.handles(net_id)
    }

    pub fn on_attachment_change(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        if payload.len() != 6 {
            return false;
        }
        let Some(role) = self.roles.get(&conn) else {
            return true;
        };
        if !crate::roles::is_human(role.role) || !role.is_alive() {
            return true;
        }
        let Some(inventories) = &mut self.inventories else {
            return true;
        };
        self.workstations
            .attachment_change(conn, payload, role.position, inventories)
    }

    /// `ForceAttachmentsCommand`: inspects or forces an attachment code on `conn`'s held firearm.
    /// Returns `(success, response, Option<(input_code, validated_code, item_type)>)`.
    pub fn force_attachments(
        &mut self,
        conn: ConnectionId,
        args: &[&str],
    ) -> (bool, String, Option<(u32, u32, i32)>) {
        let Some(inv) = &mut self.inventories else {
            return (false, "You are not holding any firearm.".to_owned(), None);
        };
        let Some((serial, item_type)) = inv.current(conn) else {
            return (false, "You are not holding any firearm.".to_owned(), None);
        };
        let Some(tmpl) = inv.firearms.templates.get(item_type).cloned() else {
            return (false, "You are not holding any firearm.".to_owned(), None);
        };
        let Some(f) = inv.firearms.get(serial) else {
            return (false, "You are not holding any firearm.".to_owned(), None);
        };
        let cur_code = f.code;
        if args.is_empty() {
            let mut out = format!(
                "\nThe attachments combination ID of the currently held firearm is {cur_code}\n\nAttachment codes, based on their order in different slots:\n"
            );
            let mut bit = 1u32;
            let len = tmpl.attachment_table.attachments.len();
            for (i, a) in tmpl.attachment_table.attachments.iter().enumerate() {
                let name = self
                    .schema
                    .enum_name("AttachmentName", i64::from(a.name_id))
                    .unwrap_or("None");
                out.push_str(&format!("{name} ("));
                if cur_code & bit != 0 {
                    out.push_str(&format!("<color=red>{bit}</color>"));
                } else {
                    out.push_str(&bit.to_string());
                }
                out.push(')');
                if i + 1 < len {
                    out.push_str(", ");
                    bit = bit.wrapping_mul(2);
                }
            }
            out.push_str("\n\nRed color indicates currently installed attachments.");
            out.push_str(
                "\n\nTo change the attachments, use <b><i>forceattachments x</i></b>, where <b><i>x</i></b> is a sum",
            );
            out.push_str(
                " of selected attachment codes. The number is later validated, so feel free to experiment - you can't break anything. ",
            );
            out.push_str(
                "Tip: You can use the plus sign if you don't want to do the math (for example: <i>forceattachments 2+64+1024</i>).",
            );
            return (true, out, None);
        }
        let text = args.join(" ");
        let mut parsed = 0u32;
        if text.contains('+') {
            for part in text.split('+') {
                if let Ok(n) = part.parse::<u32>() {
                    parsed = parsed.wrapping_add(n);
                }
            }
        }
        let ok = if parsed != 0 {
            true
        } else if let Ok(n) = text.parse::<u32>() {
            parsed = n;
            true
        } else {
            false
        };
        if !ok {
            return (false, format!("Could not parse the code: '{text}'"), None);
        }
        if !inv.on_workstation_attachment_change(conn, serial, parsed) {
            return (false, "You are not holding any firearm.".to_owned(), None);
        }
        let validated = inv.firearms.get(serial).map_or(parsed, |f| f.code);
        let response = if validated == parsed {
            format!("Successfully assigned code: {parsed}")
        } else {
            format!("Successfully assigned code: {parsed} (validated: {validated})")
        };
        (true, response, Some((parsed, validated, item_type)))
    }
}
