//! A guard shoots a Class-D with the FSP-9 of its loadout: the first draw chambers a round,
//! shots take health through the stat sync until the Class-D dies (spectator, ragdoll), and a
//! reload refills the magazine from the reserve. Every hit sends its impact effects: tracers and
//! blood on the Class-D, a bullet hole on a wall, glass cracks on both sides of a window. Needs
//! the extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::{DAMAGE_INDICATOR, HITMARKER, Ragdolls};
use sl_game::firearms::attachments::slot;
use sl_game::firearms::param::ADS_SPEED_MULTIPLIER;
use sl_game::firearms::{
    AUTOSYNC_MESSAGE, AddReason, AmmoBank, Effect, FirearmTemplates, Firearms, read_autosync,
    write_autosync,
};
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::{RelativePosition, Waypoints};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

struct Reserve {
    ammo_type: i32,
    rounds: u16,
}

impl AmmoBank for Reserve {
    fn ammo(&self, ammo: i32) -> u16 {
        if ammo == self.ammo_type {
            self.rounds
        } else {
            0
        }
    }

    fn add_ammo(&mut self, ammo: i32, delta: i32) {
        if ammo == self.ammo_type {
            self.rounds = (i32::from(self.rounds) + delta).clamp(0, i32::from(u16::MAX)) as u16;
        }
    }
}

fn automatic_shot(action: u8) -> Vec<u8> {
    // AutomaticActionModule.MessageHeader.CmdShoot.
    const SHOOT: u8 = 0;
    let mut command = NetworkWriter::new();
    command
        .write_u8(action)
        .write_u8(SHOOT)
        .write_u8(0)
        .write_u8(0);
    RelativePosition::NONE.write(&mut command);
    for component in [0.0f32, 0.0, 0.0, 1.0] {
        command.write_f32(component);
    }
    write_player_id(&mut command, 0);
    RelativePosition::NONE.write(&mut command);
    command.into_bytes()
}

fn received(server: &mut MirrorServer, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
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

/// `ImpactEffectsModule` RPCs a player received: (RpcType, the rest).
fn impacts(
    messages: &[(ConnectionId, Vec<u8>)],
    conn: ConnectionId,
    sync_id: u8,
) -> Vec<(u8, Vec<u8>)> {
    messages
        .iter()
        .filter(|(c, _)| *c == conn)
        .filter_map(|(_, m)| {
            let (id, body) = unpack(m).ok()?;
            if id != message_id(AUTOSYNC_MESSAGE) {
                return None;
            }
            let (_, _, data) = read_autosync(body).ok()?;
            (data.first() == Some(&sync_id)).then(|| (data[1], data[2..].to_vec()))
        })
        .collect()
}

/// A world of one box collider on a layer, 3 m in front of the origin.
fn wall(layer: u8, group: u32) -> sl_physics::PhysicsWorld {
    let mut names = vec![String::new(); 32];
    names[0] = "Default".into();
    names[14] = "Glass".into();
    let layers = sl_physics::Layers {
        names,
        collision_matrix: vec![u32::MAX; 32],
    };
    let cube = sl_physics::math::Affine([
        [4.0, 0.0, 0.0, 0.0],
        [0.0, 6.0, 0.0, 0.0],
        [0.0, 0.0, 0.2, 3.0],
    ]);
    sl_physics::PhysicsWorld::new(
        layers,
        Vec::new(),
        vec![(sl_physics::Shape::Box, cube, layer, false, group, 0)],
    )
}

/// A world of a breakable window (its colliders on the Glass layer, in `group`) 3 m ahead and
/// a wall 6 m ahead, so a shot that breaks the window reaches the wall behind it.
fn window_and_wall(group: u32) -> sl_physics::PhysicsWorld {
    let mut names = vec![String::new(); 32];
    names[0] = "Default".into();
    names[14] = "Glass".into();
    let layers = sl_physics::Layers {
        names,
        collision_matrix: vec![u32::MAX; 32],
    };
    let pane = sl_physics::math::Affine([
        [4.0, 0.0, 0.0, 0.0],
        [0.0, 6.0, 0.0, 0.0],
        [0.0, 0.0, 0.2, 3.0],
    ]);
    let wall = sl_physics::math::Affine([
        [4.0, 0.0, 0.0, 0.0],
        [0.0, 6.0, 0.0, 0.0],
        [0.0, 0.0, 0.2, 6.0],
    ]);
    sl_physics::PhysicsWorld::new(
        layers,
        Vec::new(),
        vec![
            (sl_physics::Shape::Box, pane, 14, false, group, 0),
            (sl_physics::Shape::Box, wall, 0, false, 0, 0),
        ],
    )
}

fn at(z: f32) -> RelativePosition {
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: (z * 256.0) as i16,
        out_of_range: false,
    }
}

fn place(session: &mut Session, conn: ConnectionId, z: f32, rot_h: u16) {
    let data = SyncData {
        movement_state: 1,
        position: Some(at(z)),
        rotation: Some((rot_h, 32768)),
        custom: false,
    };
    let mut w = NetworkWriter::new();
    data.write(&mut w);
    assert!(session.on_fpc_from_client(conn, w.as_bytes()));
}

#[test]
fn firearm_draws_gate_aim_with_extracted_animators() {
    struct EmptyReserve;
    impl AmmoBank for EmptyReserve {
        fn ammo(&self, _: i32) -> u16 {
            0
        }
        fn add_ammo(&mut self, _: i32, _: i32) {}
    }

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    let templates = FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let guns = [
        item::GUN_COM15,
        item::GUN_COM18,
        item::GUN_COM45,
        item::GUN_FSP9,
        item::GUN_CROSSVEC,
        item::GUN_E11SR,
        item::GUN_AK,
        item::GUN_LOGICER,
        item::GUN_FRMG0,
        item::GUN_A7,
        item::GUN_REVOLVER,
        item::GUN_SHOTGUN,
        item::PARTICLE_DISRUPTOR,
        item::GUN_SCP127,
    ];
    let mut firearms = Firearms::new(templates.clone());
    for (i, item_type) in guns.into_iter().enumerate() {
        let serial = (i + 1) as u16;
        let template = templates
            .get(item_type)
            .unwrap_or_else(|| panic!("firearm {item_type} is missing from extracted items.json"));
        let ads = template
            .inaccuracy_tmpl
            .ads_sync_id
            .expect("firearm ADS module");
        let mut bank = EmptyReserve;
        firearms.on_added(serial, item_type, AddReason::AdminCommand, 0, &mut bank);
        for now in [0.0, 12.0] {
            firearms.on_equipped(serial, now);
            firearms
                .on_command(serial, &[ads, 1], &mut bank, now)
                .unwrap();
            firearms.update(serial, &mut bank, now + 0.05);
            assert!(
                !firearms.get(serial).unwrap().inaccuracy.ads_target(),
                "item {item_type} aims mid-draw"
            );
            let effects = firearms.update(serial, &mut bank, now + 10.0);
            assert!(
                firearms.get(serial).unwrap().inaccuracy.ads_target(),
                "item {item_type} never becomes ready, check its animator in items.json"
            );
            assert!(effects.iter().any(|effect| matches!(effect, Effect::Rpc { payload, .. } if payload.first() == Some(&ads) && payload.len() == 5)));
            firearms.on_holstered(serial);
        }
    }
}

#[test]
fn repeated_reload_does_not_end_the_clients_active_reload() {
    // AnimatorReloaderModuleBase.ReloaderMessageHeader and
    // AutomaticActionModule.MessageHeader / RejectionReason.
    const RELOAD: u8 = 0;
    const STOP: u8 = 2;
    const REQUEST_REJECTED: u8 = 3;
    const REJECTION: u8 = 6;
    const MODULE_BUSY: u8 = 2;

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    let templates = FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let template = templates
        .get(item::GUN_FSP9)
        .expect("regenerate items.json: FSP-9 template missing");
    let action = template.action_sync_id();
    let reloader = template.reloader_sync_id();
    let mut firearms = Firearms::new(templates.clone());
    let mut reserve = Reserve {
        ammo_type: item::AMMO_9,
        rounds: 90,
    };
    let serial = 42;
    firearms.on_added(
        serial,
        item::GUN_FSP9,
        AddReason::StartingItem,
        0,
        &mut reserve,
    );
    firearms.on_equipped(serial, 0.0);
    firearms.update(serial, &mut reserve, 3.0);
    assert!(firearms.get(serial).unwrap().cocked());

    let reload = [reloader, RELOAD];
    firearms
        .on_command(serial, &reload, &mut reserve, 4.0)
        .unwrap();
    assert!(firearms.get(serial).unwrap().busy());
    let duplicate = firearms
        .on_command(serial, &reload, &mut reserve, 4.1)
        .unwrap();
    assert!(duplicate.iter().any(|effect| matches!(effect,
        Effect::Rpc { payload, .. } if payload == &[reloader, REQUEST_REJECTED])));
    assert!(
        duplicate.iter().all(|effect| !matches!(effect,
        Effect::Rpc { payload, .. } if payload == &[reloader, STOP])),
        "a rejected request must not stop an already running reload on the client"
    );

    let shoot = automatic_shot(action);
    firearms
        .on_command(serial, &shoot, &mut reserve, 4.2)
        .unwrap();
    let busy = firearms.update(serial, &mut reserve, 4.2);
    assert!(busy.iter().any(|effect| matches!(effect,
        Effect::Rpc { payload, .. } if payload == &[action, REJECTION, MODULE_BUSY, reloader])));
    let trace = busy.iter().find_map(|effect| match effect {
        Effect::Log(line) if line.starts_with("shot rejected ") => Some(line),
        _ => None,
    });
    if std::env::var("SLRUSTED_SHOT_TRACE").as_deref() == Ok("1") {
        let trace = trace.expect("enabled diagnostics should include the rejected command");
        for expected in [
            "reason=module_busy".to_owned(),
            "command_id=1".to_owned(),
            format!("blocked_sync={reloader}"),
            format!("serial={serial}"),
            "chamber=1".to_owned(),
        ] {
            assert!(trace.contains(&expected), "missing {expected}: {trace}");
        }
    } else {
        assert!(
            trace.is_none(),
            "shot diagnostics must be disabled by default"
        );
    }

    firearms.update(serial, &mut reserve, 10.0);
    assert!(!firearms.get(serial).unwrap().busy());
    firearms
        .on_command(serial, &shoot, &mut reserve, 10.0)
        .unwrap();
    assert!(
        firearms
            .update(serial, &mut reserve, 10.0)
            .iter()
            .any(|effect| matches!(effect, Effect::Shot(_)))
    );
}

#[test]
fn queued_or_cooling_shots_prevent_reload_from_preempting_them() {
    // AnimatorReloaderModuleBase.ReloaderMessageHeader.
    const RELOAD: u8 = 0;
    const REQUEST_REJECTED: u8 = 3;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    let templates = FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let template = templates
        .get(item::GUN_FSP9)
        .expect("regenerate items.json: FSP-9 template missing");
    let action = template.action_sync_id();
    let reloader = template.reloader_sync_id();
    let mut firearms = Firearms::new(templates);
    let mut reserve = Reserve {
        ammo_type: item::AMMO_9,
        rounds: 90,
    };
    let serial = 45;
    firearms.on_added(
        serial,
        item::GUN_FSP9,
        AddReason::StartingItem,
        0,
        &mut reserve,
    );
    firearms.on_equipped(serial, 0.0);
    firearms.update(serial, &mut reserve, 3.0);

    firearms
        .on_command(serial, &automatic_shot(action), &mut reserve, 4.0)
        .unwrap();
    let reload = [reloader, RELOAD];
    let refused = firearms
        .on_command(serial, &reload, &mut reserve, 4.0)
        .unwrap();
    assert!(
        refused.iter().any(|effect| matches!(effect,
        Effect::Rpc { payload, .. } if payload == &[reloader, REQUEST_REJECTED])),
        "a queued shot must block the reload request"
    );
    assert!(
        firearms
            .update(serial, &mut reserve, 4.0)
            .iter()
            .any(|effect| matches!(effect, Effect::Shot(_))),
        "the queued shot must fire instead of being rejected by the new reload"
    );

    let refused = firearms
        .on_command(serial, &reload, &mut reserve, 4.01)
        .unwrap();
    assert!(
        refused.iter().any(|effect| matches!(effect,
        Effect::Rpc { payload, .. } if payload == &[reloader, REQUEST_REJECTED])),
        "the action remains busy during its shot cooldown"
    );
    firearms.update(serial, &mut reserve, 4.2);
    firearms
        .on_command(serial, &reload, &mut reserve, 4.2)
        .unwrap();
    assert!(
        firearms.get(serial).unwrap().busy(),
        "reload starts once the action is idle"
    );
}

#[test]
fn queued_shots_survive_holster_but_not_drop() {
    // AutomaticActionModule.MessageHeader.RpcRejectionReason / RejectionReason.TimedOut.
    const REJECTION: u8 = 6;
    const TIMED_OUT: u8 = 1;
    const NO_BUSY_MODULE: u8 = 0;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    let templates = FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let action = templates
        .get(item::GUN_FSP9)
        .expect("regenerate items.json: FSP-9 template missing")
        .action_sync_id();
    let mut firearms = Firearms::new(templates);
    let mut reserve = Reserve {
        ammo_type: item::AMMO_9,
        rounds: 90,
    };
    let serial = 46;
    firearms.on_added(
        serial,
        item::GUN_FSP9,
        AddReason::StartingItem,
        0,
        &mut reserve,
    );
    firearms.on_equipped(serial, 0.0);
    firearms.update(serial, &mut reserve, 3.0);
    let shoot = automatic_shot(action);

    firearms
        .on_command(serial, &shoot, &mut reserve, 4.0)
        .unwrap();
    firearms.on_holstered(serial);
    firearms.on_equipped(serial, 4.1);
    assert!(
        firearms
            .update(serial, &mut reserve, 4.1)
            .iter()
            .any(|effect| matches!(effect, Effect::Shot(_))),
        "a queued shot remains on the same inventory instance after a quick switch"
    );

    firearms.update(serial, &mut reserve, 4.5);
    firearms
        .on_command(serial, &shoot, &mut reserve, 4.5)
        .unwrap();
    firearms.on_holstered(serial);
    firearms.on_equipped(serial, 5.0);
    let timed_out = firearms.update(serial, &mut reserve, 5.0);
    assert!(
        timed_out.iter().any(|effect| matches!(effect,
        Effect::Rpc { payload, .. } if payload == &[action, REJECTION, TIMED_OUT, NO_BUSY_MODULE])),
        "a pending request that ages out while holstered gets a timeout response"
    );
    assert!(
        timed_out
            .iter()
            .all(|effect| !matches!(effect, Effect::Shot(_)))
    );

    firearms
        .on_command(serial, &shoot, &mut reserve, 6.0)
        .unwrap();
    firearms.on_holstered(serial);
    firearms.on_pickup_removed(serial);
    firearms.on_picked_up(serial, false, 6.05);
    firearms.on_equipped(serial, 6.1);
    assert!(
        firearms
            .update(serial, &mut reserve, 6.1)
            .iter()
            .all(|effect| !matches!(effect, Effect::Shot(_))),
        "a dropped weapon must not transfer its previous owner's pending shot"
    );
}

#[test]
fn logicer_empty_reload_returns_to_fire_ready() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    assert!(path.exists(), "missing required items.json");
    let templates = FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let tmpl = templates.get(item::GUN_LOGICER).unwrap().clone();
    let (action, reloader) = (tmpl.action_sync_id(), tmpl.reloader_sync_id());
    let mut firearms = Firearms::new(templates);
    let mut reserve = Reserve {
        ammo_type: item::AMMO_762,
        rounds: 100,
    };
    let serial = 98;
    firearms.on_added(
        serial,
        item::GUN_LOGICER,
        AddReason::AdminCommand,
        0,
        &mut reserve,
    );
    firearms.on_equipped(serial, 0.0);
    firearms.update(serial, &mut reserve, 3.0);
    let shoot = automatic_shot(action);
    let mut t = 4.0;
    for _ in 0..101 {
        firearms
            .on_command(serial, &shoot, &mut reserve, t)
            .unwrap();
        firearms.update(serial, &mut reserve, t);
        t += 0.25;
    }
    assert_eq!(firearms.get(serial).unwrap().magazine_ammo(), 0);
    assert!(!firearms.get(serial).unwrap().cocked());
    firearms
        .on_command(serial, &[reloader, 0], &mut reserve, t)
        .unwrap();
    for _ in 0..240 {
        t += 0.05;
        firearms.update(serial, &mut reserve, t);
    }
    assert_eq!(firearms.get(serial).unwrap().magazine_ammo(), 100);
    assert!(
        firearms.get(serial).unwrap().cocked(),
        "empty reload must run the charge animation event"
    );
    firearms
        .on_command(serial, &shoot, &mut reserve, t)
        .unwrap();
    let events = firearms.update(serial, &mut reserve, t + 0.01);
    assert!(
        events.iter().any(|e| matches!(e, Effect::Shot(_))),
        "no shot after empty reload"
    );
}

#[test]
fn logicer_unload_waits_for_the_extracted_magazine_removal_event() {
    // AnimatorReloaderModuleBase.ReloaderMessageHeader.Unload.
    const UNLOAD: u8 = 1;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    let templates = FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let reloader = templates
        .get(item::GUN_LOGICER)
        .expect("regenerate items.json: Logicer template missing")
        .reloader_sync_id();
    let mut firearms = Firearms::new(templates);
    let mut reserve = Reserve {
        ammo_type: item::AMMO_762,
        rounds: 0,
    };
    let serial = 43;
    firearms.on_added(
        serial,
        item::GUN_LOGICER,
        AddReason::AdminCommand,
        0,
        &mut reserve,
    );
    firearms.on_equipped(serial, 0.0);
    firearms.update(serial, &mut reserve, 3.0);
    let original_ammo = firearms.get(serial).unwrap().magazine_ammo();
    assert!(original_ammo > 0);

    firearms
        .on_command(serial, &[reloader, UNLOAD], &mut reserve, 4.0)
        .unwrap();
    firearms.update(serial, &mut reserve, 5.0);
    assert!(firearms.get(serial).unwrap().busy());
    assert_eq!(
        firearms.get(serial).unwrap().magazine_ammo(),
        original_ammo,
        "the magazine must remain until the removal event"
    );
    assert_eq!(reserve.rounds, 0);
    firearms.update(serial, &mut reserve, 6.0);
    assert_eq!(firearms.get(serial).unwrap().magazine_ammo(), 0);
    assert_eq!(i32::from(reserve.rounds), original_ammo);
    firearms.update(serial, &mut reserve, 8.0);
    assert!(!firearms.get(serial).unwrap().busy());
}

/// The Logicer's reload and load clips carry their lid and box sounds as `PlayNormal`
/// clip events; the server animator fires them, so they broadcast at the normal range.
#[test]
fn logicer_reload_plays_the_clip_event_sounds() {
    // AnimatorReloaderModuleBase.ReloaderMessageHeader.Reload / Unload.
    const RELOAD: u8 = 0;
    const UNLOAD: u8 = 1;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    let templates = FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let reloader = templates
        .get(item::GUN_LOGICER)
        .expect("regenerate items.json: Logicer template missing")
        .reloader_sync_id();
    let mut firearms = Firearms::new(templates);
    let mut reserve = Reserve {
        ammo_type: item::AMMO_762,
        rounds: 100,
    };
    let serial = 43;
    firearms.on_added(
        serial,
        item::GUN_LOGICER,
        AddReason::AdminCommand,
        0,
        &mut reserve,
    );
    firearms.on_equipped(serial, 0.0);
    firearms.update(serial, &mut reserve, 3.0);

    let mut audio_events = Vec::new();
    firearms
        .on_command(serial, &[reloader, UNLOAD], &mut reserve, 4.0)
        .unwrap();
    let mut t = 4.0;
    while t < 8.0 {
        audio_events.extend(firearms.update(serial, &mut reserve, t));
        t += 0.05;
    }
    firearms
        .on_command(serial, &[reloader, RELOAD], &mut reserve, 8.0)
        .unwrap();
    let mut t = 8.0;
    while t < 13.0 {
        audio_events.extend(firearms.update(serial, &mut reserve, t));
        t += 0.05;
    }
    let normal = audio_events
        .iter()
        .filter(|e| matches!(e, Effect::Audio(req) if req.range == 12.0))
        .count();
    assert!(
        normal >= 6,
        "the unload and load lid/box sounds broadcast at the normal range, got {normal}"
    );
}

#[test]
fn e11_extended_magazine_uses_its_own_reload_animation() {
    // AnimatorReloaderModuleBase.ReloaderMessageHeader.Reload.
    const RELOAD: u8 = 0;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    let templates = FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let template = templates
        .get(item::GUN_E11SR)
        .expect("regenerate items.json: E-11-SR template missing");
    let extended = template
        .attachment_table
        .attachments
        .iter()
        .enumerate()
        .filter(|(_, attachment)| attachment.slot == slot::AMMUNITION)
        .nth(1)
        .expect("regenerate items.json: E-11-SR extended magazine missing")
        .0;
    let preference = 1u32 << extended;
    let reloader = template.reloader_sync_id();
    let mut firearms = Firearms::new(templates);
    let mut reserve = Reserve {
        ammo_type: item::AMMO_556,
        rounds: 100,
    };
    let serial = 44;
    firearms.on_added(
        serial,
        item::GUN_E11SR,
        AddReason::AdminCommand,
        preference,
        &mut reserve,
    );
    assert_ne!(firearms.get(serial).unwrap().code & preference, 0);
    firearms.on_equipped(serial, 0.0);
    firearms.update(serial, &mut reserve, 3.0);
    assert_eq!(firearms.get(serial).unwrap().chambered(), 1);
    let before = firearms.get(serial).unwrap().magazine_ammo();
    firearms
        .on_command(serial, &[reloader, RELOAD], &mut reserve, 4.0)
        .unwrap();
    firearms.update(serial, &mut reserve, 6.5);
    assert_eq!(
        firearms.get(serial).unwrap().magazine_ammo(),
        before,
        "the extended magazine is filled at its own animation event"
    );
    firearms.update(serial, &mut reserve, 7.1);
    assert_eq!(firearms.get(serial).unwrap().magazine_ammo(), before + 1);
    assert_eq!(reserve.rounds, 99);
    firearms.update(serial, &mut reserve, 7.5);
    assert!(
        firearms.get(serial).unwrap().busy(),
        "the extended-magazine reload is still active at 3.5 seconds"
    );
    firearms.update(serial, &mut reserve, 8.5);
    assert!(!firearms.get(serial).unwrap().busy());
}

#[test]
fn guard_shoots_class_d() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
        root.join("world/items.json"),
    ];
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let items = ItemData::parse(&std::fs::read_to_string(&paths[4]).unwrap()).unwrap();
    let Some(fsp9) = items.firearms.get(item::GUN_FSP9).cloned() else {
        eprintln!("skipped: items.json predates the firearm data");
        return;
    };
    use rand::SeedableRng as _;
    let mut rng = rand::rngs::StdRng::seed_from_u64(12345);
    let spawnpoints = RoleSpawnpoints::new(&roles, &facility, &mut rng);
    let waypoints = Waypoints::from_net_ids(vec![(100, [0.0, 0.0, 0.0]), (101, [40.0, 0.0, 0.0])]);

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        spawnpoints,
        waypoints,
        None,
        20,
    );
    session.set_inventories(Inventories::new(items));
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        role::FACILITY_GUARD,
        &players,
        &mut world,
        &mut server,
        0.1,
        &mut rng,
    );
    session.set_role(
        2,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        0.1,
        &mut rng,
    );
    session.update(&players, &mut world, &mut server, &ready, 0.2);
    received(&mut server, 0.2);
    assert_eq!(session.health(2).unwrap().health, 100.0);

    // A door's permission callback reaches both the holder and the observing player over
    // the same Autosync envelope used by the real client.
    let card = session
        .inventories()
        .unwrap()
        .items(1)
        .into_iter()
        .find(|(_, item_type)| *item_type == item::KEYCARD_GUARD)
        .unwrap()
        .0;
    session
        .inventories_mut()
        .unwrap()
        .select(1, &card.to_le_bytes(), &players, &mut world)
        .unwrap();
    session.on_keycard_permission_used(
        1,
        &sl_game::doors::PermissionFeedback {
            required: sl_game::doors::permission::CONTAINMENT_LEVEL_ONE,
            success: true,
            requester: Some("Door_Test".to_owned()),
        },
    );
    session.update(&players, &mut world, &mut server, &ready, 0.21);
    let messages = received(&mut server, 0.25);
    for conn in [1, 2] {
        assert!(
            messages
                .iter()
                .filter(|(receiver, _)| *receiver == conn)
                .any(|(_, message)| {
                    unpack(message)
                        .ok()
                        .and_then(|(id, bytes)| {
                            (id == message_id(AUTOSYNC_MESSAGE))
                                .then(|| read_autosync(bytes).ok())
                                .flatten()
                        })
                        .is_some_and(|(serial, item_type, payload)| {
                            serial == card
                                && item_type == item::KEYCARD_GUARD
                                && payload == [sl_game::keycards::autosync::ON_KEYCARD_USED, 1]
                        })
                }),
            "connection {conn} received the keycard use event"
        );
    }

    // The guard faces the Class-D five metres ahead and draws the FSP-9.
    place(&mut session, 1, 0.0, 0);
    place(&mut session, 2, 5.0, 0);
    let serial = session
        .inventories()
        .unwrap()
        .items(1)
        .iter()
        .find(|(_, t)| *t == item::GUN_FSP9)
        .unwrap()
        .0;
    let select = serial.to_le_bytes();
    session
        .inventories_mut()
        .unwrap()
        .select(1, &select, &players, &mut world)
        .unwrap();
    let fa = session.inventories().unwrap().firearms.get(serial).unwrap();
    assert_eq!(
        fa.magazine_ammo(),
        30,
        "loaded from the 60 rounds of the loadout"
    );
    assert!(!fa.cocked());
    let ads_sync = fsp9.inaccuracy_tmpl.ads_sync_id.expect("FSP-9 ADS module");
    let speed = fsp9.attachments_value(fa.code, ADS_SPEED_MULTIPLIER) / 0.28;
    let ads_cmd = |input: &[u8]| {
        let mut writer = NetworkWriter::new();
        let mut payload = vec![ads_sync];
        payload.extend_from_slice(input);
        write_autosync(&mut writer, serial, item::GUN_FSP9, &payload);
        writer.into_bytes()
    };
    let ads_updates = |messages: &[(ConnectionId, Vec<u8>)]| {
        messages
            .iter()
            .filter(|(conn, _)| *conn == 2)
            .filter_map(|(_, message)| {
                let (id, body) = unpack(message).ok()?;
                if id != message_id(AUTOSYNC_MESSAGE) {
                    return None;
                }
                let (s, item_type, data) = read_autosync(body).ok()?;
                let (&header, payload) = data.split_first()?;
                (s == serial && item_type == item::GUN_FSP9 && header == ads_sync).then(|| {
                    if payload.is_empty() {
                        None
                    } else {
                        Some(f32::from_le_bytes(payload.try_into().unwrap()))
                    }
                })
            })
            .collect::<Vec<_>>()
    };
    assert!(!session.on_autosync(1, &ads_cmd(&[]), 0.3));
    assert!(!session.on_autosync(1, &ads_cmd(&[2]), 0.3));
    assert!(!session.on_autosync(1, &ads_cmd(&[1, 0]), 0.3));
    assert!(session.on_autosync(1, &ads_cmd(&[1]), 0.3));
    session.update(&players, &mut world, &mut server, &ready, 0.3);
    assert_eq!(ads_updates(&received(&mut server, 0.3)), vec![Some(-speed)]);
    let mut t = 0.3;
    while t < 2.0 {
        session.update(&players, &mut world, &mut server, &ready, t);
        t += 0.05;
    }
    let fa = session.inventories().unwrap().firearms.get(serial).unwrap();
    assert!(
        fa.cocked() && fa.chambered() == 1,
        "the first draw chambers a round"
    );
    assert_eq!(ads_updates(&received(&mut server, t)), vec![Some(speed)]);

    let victim_id = players.get(2).unwrap().player_id;
    let shoot = |now: f64| {
        let mut cmd = NetworkWriter::new();
        cmd.write_u8(fsp9.action_sync_id())
            .write_u8(0)
            .write_u8(29)
            .write_u8(0);
        at(0.0).write(&mut cmd);
        for c in [0.0f32, 0.0, 0.0, 1.0] {
            cmd.write_f32(c);
        }
        write_player_id(&mut cmd, victim_id);
        at(5.0).write(&mut cmd);
        let mut w = NetworkWriter::new();
        write_autosync(&mut w, serial, item::GUN_FSP9, cmd.as_bytes());
        let _ = now;
        w.into_bytes()
    };
    let mut hits = 0;
    let mut shots = 0;
    while session.role(2).unwrap().role == role::CLASS_D && shots < 30 {
        assert!(session.on_autosync(1, &shoot(t), t));
        let logs = session.update(&players, &mut world, &mut server, &ready, t);
        hits += logs
            .iter()
            .filter(|l| l.contains("shot connection 2"))
            .count();
        shots += 1;
        t += 0.2;
        session.update(&players, &mut world, &mut server, &ready, t);
    }
    assert_eq!(
        session.role(2).unwrap().role,
        role::SPECTATOR,
        "{hits} hits"
    );
    // The aim sits on the head/body border: headshots (x2) kill in three.
    assert!(hits >= 3, "a Class-D takes several 9 mm rounds ({hits})");
    let messages = received(&mut server, t);
    assert!(
        ads_updates(&messages).is_empty(),
        "firing does not toggle ADS"
    );
    let ids = |conn: ConnectionId, name: &str| {
        messages
            .iter()
            .filter(|(c, m)| *c == conn && unpack(m).unwrap().0 == message_id(name))
            .count()
    };
    assert!(ids(1, HITMARKER) > 0);
    assert!(ids(2, DAMAGE_INDICATOR) > 0);
    assert!(ids(2, AUTOSYNC_MESSAGE) > 0, "others see the gunshots");
    let (fx, _, settings) = fsp9
        .impact_effects(0)
        .expect("the FSP-9 has impact effects");
    let seen = impacts(&messages, 2, fx);
    assert_eq!(
        seen.iter().filter(|(t, _)| *t == 1).count(),
        hits,
        "a tracer per hit"
    );
    let blood: Vec<_> = seen.iter().filter(|(t, _)| *t == 3).collect();
    assert_eq!(blood.len(), hits, "blood and the hit effect on the Class-D");
    // The role (sbyte) ends the message, the hitbox index (head 4, body 0) before it. The
    // killing shot is sent after the death (as KillPlayer sets the role before the effects).
    let (alive, last) = blood.split_at(blood.len() - 1);
    assert!(
        alive
            .iter()
            .all(|(_, d)| d[d.len() - 1] as i8 == role::CLASS_D)
    );
    // The aim sits on the head/body border, but the 9 mm spread (`HitscanHitregModule`'s
    // `Vector3.Slerp` cone) can graze a limb: every message still carries one of the model's
    // hitbox indices (body 0, limbs 1-3, head 4).
    assert!(alive.iter().all(|(_, d)| d[d.len() - 2] <= 4));
    assert_eq!(last[0].1[last[0].1.len() - 1] as i8, role::SPECTATOR);
    assert!(seen.iter().all(|(t, _)| *t != 0), "no walls here");
    let fa = session.inventories().unwrap().firearms.get(serial).unwrap();
    // One round chambered at the draw, one more for each shot.
    assert_eq!(fa.magazine_ammo(), 30 - shots - 1);
    eprintln!("{shots} shots, {hits} hits");

    // Reload: 30 rounds left in reserve refill the magazine.
    let mut cmd = NetworkWriter::new();
    cmd.write_u8(fsp9.reloader_sync_id()).write_u8(0);
    let mut w = NetworkWriter::new();
    write_autosync(&mut w, serial, item::GUN_FSP9, cmd.as_bytes());
    assert!(session.on_autosync(1, w.as_bytes(), t));
    let end = t + 6.0;
    while t < end {
        session.update(&players, &mut world, &mut server, &ready, t);
        t += 0.1;
    }
    let fa = session.inventories().unwrap().firearms.get(serial).unwrap();
    assert_eq!(fa.magazine_ammo(), 30);
    assert!(!fa.busy());
    assert_eq!(
        ads_updates(&received(&mut server, t)),
        vec![Some(-speed), Some(speed)]
    );

    // A wall: a bullet hole (ServerSendImpactDecal); glass: a crack on each side.
    // A breakable window three metres ahead, with its colliders in the physics group of its
    // net id (as `build_collisions` groups the Glass layer of the map).
    // This pane survives a single FSP-9 hit and breaks within the tested sequence.
    // Other BreakableGlass prefabs have different health and cannot be selected by map order.
    // (15.0 removed the Gate A elevator panes; this checkpoint pane also has Health 45.)
    let window_template = templates
        .nested
        .get(&(
            "HCZ_EZ_Checkpoint Part".into(),
            "HCZ_EZ_Checkpoint Part/Checkpoint/Glass & Reflection Probes 1 1/Checkpoint Breakable Glass".into(),
        ))
        .expect("the checkpoint glass fixture is present in identities.json")
        .clone();
    let window_id = world.spawn(
        &mut server,
        sl_game::objects::instantiate(&window_template),
        None,
        t,
    );
    session.register_facility_object(
        window_id,
        &window_template,
        [0.0, 0.0, 3.0],
        [0.0, 0.0, 0.0, 1.0],
        None,
        &mut world,
    );
    let window_component = window_template
        .behaviour_index("MapGeneration.Spawnables.BreakableGlass")
        .unwrap();
    let is_broken = window_template.behaviours[window_component]
        .sync_var_index("_isBroken")
        .unwrap();
    let broken = |world: &World| {
        world.get(window_id).unwrap().components[window_component]
            .state()
            .sync_vars
            .get(is_broken)
            == [1]
    };
    for (layer, decal, count) in [(0u8, settings.bullethole, 1), (14, settings.glass_crack, 2)] {
        let group = if layer == 14 { window_id } else { 0 };
        session.set_physics(wall(layer, group), &world);
        received(&mut server, t);
        assert!(session.on_autosync(1, &shoot(t), t));
        session.update(&players, &mut world, &mut server, &ready, t);
        t += 0.5;
        session.update(&players, &mut world, &mut server, &ready, t);
        let seen = impacts(&received(&mut server, t), 2, fx);
        let decals: Vec<_> = seen.iter().filter(|(t, _)| *t == 0).collect();
        assert_eq!(decals.len(), count, "layer {layer}: {seen:?}");
        assert!(decals.iter().all(|(_, d)| d[0] == decal));
        assert_eq!(seen.iter().filter(|(t, _)| *t == 1).count(), 1, "a tracer");
    }
    assert!(
        !broken(&world),
        "the first glass hit leaves the pane intact"
    );
    // The glass shots damage the window; once it breaks, its colliders stop blocking rays and
    // further shots leave no glass cracks.
    for _ in 0..4 {
        if broken(&world) {
            break;
        }
        assert!(session.on_autosync(1, &shoot(t), t));
        session.update(&players, &mut world, &mut server, &ready, t);
        t += 0.5;
        session.update(&players, &mut world, &mut server, &ready, t);
    }
    assert!(broken(&world), "the window took the glass shots");
    let world_ray = |session: &Session| {
        session
            .physics()
            .unwrap()
            .raycast([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 10.0, 1 << 14)
    };
    assert!(
        world_ray(&session).is_none(),
        "a broken window stops blocking rays"
    );
    // Drop the decals of the shots that broke it, then shoot through the hole at the wall
    // behind: a bullet hole and a tracer, no crack.
    received(&mut server, t);
    session.set_physics(window_and_wall(window_id), &world);
    assert!(session.on_autosync(1, &shoot(t), t));
    session.update(&players, &mut world, &mut server, &ready, t);
    t += 0.5;
    session.update(&players, &mut world, &mut server, &ready, t);
    let seen = impacts(&received(&mut server, t), 2, fx);
    let decals: Vec<_> = seen.iter().filter(|(rpc, _)| *rpc == 0).collect();
    assert_eq!(decals.len(), 1, "the wall behind the hole: {seen:?}");
    assert_eq!(decals[0].1[0], settings.bullethole, "no glass crack");
    assert_eq!(seen.iter().filter(|(t, _)| *t == 1).count(), 1, "a tracer");

    t += 0.1;
    assert!(session.on_autosync(1, &ads_cmd(&[0]), t));
    session.update(&players, &mut world, &mut server, &ready, t);
    assert_eq!(ads_updates(&received(&mut server, t)), vec![Some(-speed)]);
    t += 0.1;
    assert!(session.on_autosync(1, &ads_cmd(&[1]), t));
    session.update(&players, &mut world, &mut server, &ready, t);
    assert_eq!(ads_updates(&received(&mut server, t)), vec![Some(speed)]);
    session.select_inventory_item(1, 0, &players, &mut world, &mut server, t);
    t += 0.1;
    session.update(&players, &mut world, &mut server, &ready, t);
    assert_eq!(ads_updates(&received(&mut server, t)), vec![None]);
    assert!(
        session.on_autosync(1, &ads_cmd(&[1]), t),
        "late input to a holstered item is ignored"
    );
    session.select_inventory_item(1, serial, &players, &mut world, &mut server, t);
    t += 2.0;
    session.update(&players, &mut world, &mut server, &ready, t);
    assert_eq!(ads_updates(&received(&mut server, t)), vec![Some(-speed)]);

    t += 0.1;
    assert!(session.on_autosync(1, &ads_cmd(&[1]), t));
    session.update(&players, &mut world, &mut server, &ready, t);
    assert_eq!(ads_updates(&received(&mut server, t)), vec![Some(speed)]);
    t += 0.1;
    session.set_role(
        1,
        role::SCIENTIST,
        &players,
        &mut world,
        &mut server,
        t,
        &mut rng,
    );
    session.update(&players, &mut world, &mut server, &ready, t);
    assert_eq!(ads_updates(&received(&mut server, t)), vec![None]);
}
