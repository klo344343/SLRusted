//! Revolver and shotgun server actions against the extracted prefabs: the revolver's
//! double-action rotation, cocking, speedloader reload with its withheld-clip refund and
//! the roulette spin; the shotgun's staged shell loading, pump cycle, reload cancel and
//! per-barrel shots. Needs the extracted data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;

use mirror_proto::NetworkWriter;
use sl_game::firearms::{
    AddReason, AmmoBank, Effect, FirearmTemplates, Firearms, Shot, ShotKind, write_autosync,
};
use sl_game::fpc::write_player_id;
use sl_game::inventory::item;
use sl_game::waypoints::RelativePosition;

struct Bank(HashMap<i32, u16>);

impl AmmoBank for Bank {
    fn ammo(&self, t: i32) -> u16 {
        self.0.get(&t).copied().unwrap_or(0)
    }
    fn add_ammo(&mut self, t: i32, delta: i32) {
        let v = self.0.entry(t).or_default();
        *v = (*v as i32 + delta).clamp(0, u16::MAX as i32) as u16;
    }
}

fn templates() -> Option<FirearmTemplates> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return None;
    }
    Some(FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap())
}

fn backtrack_cmd(sync_id: u8, header: Option<u8>) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u8(sync_id);
    if let Some(h) = header {
        w.write_u8(h);
    }
    RelativePosition::NONE.write(&mut w);
    for c in [0.0f32, 0.0, 0.0, 1.0] {
        w.write_f32(c);
    }
    write_player_id(&mut w, 0);
    RelativePosition::NONE.write(&mut w);
    w.into_bytes()
}

fn shots(out: &[Effect]) -> Vec<&Shot> {
    out.iter()
        .filter_map(|e| match e {
            Effect::Shot(s) => Some(s),
            _ => None,
        })
        .collect()
}

/// Ticks the held firearm until `end`, collecting every effect.
fn run(fa: &mut Firearms, serial: u16, bank: &mut Bank, from: f64, end: f64) -> Vec<Effect> {
    let mut out = Vec::new();
    let mut t = from;
    while t < end {
        out.extend(fa.update(serial, bank, t));
        t += 0.05;
    }
    out
}

#[test]
fn revolver_double_action_rotates_and_fires_six() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 6);
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    let mut t = 0.5;
    let mut fired = 0;
    let mut dry = 0;
    for _ in 0..8 {
        // StartPulling then CmdShoot, as the owning client does after DoubleActionTime.
        fa.on_command(serial, &[action, 7], &mut bank, t).unwrap();
        let mut out = fa
            .on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, t + 0.09)
            .unwrap();
        out.extend(run(&mut fa, serial, &mut bank, t + 0.09, t + 0.5));
        fired += shots(&out).len();
        dry += out
            .iter()
            .filter(|e| matches!(e, Effect::Rpc { payload, .. } if payload.first() == Some(&action) && payload.get(1) == Some(&4)))
            .count();
        t += 0.5;
    }
    assert_eq!(fired, 6, "six live chambers");
    assert_eq!(dry, 2, "then dry fires");
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 0);
    // Every shot is a single .44 hitscan with the primary hitreg's damage.
    let mut out = {
        fa.on_command(serial, &[action, 7], &mut bank, t).unwrap();
        fa.on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, t + 0.09)
            .unwrap()
    };
    out.extend(run(&mut fa, serial, &mut bank, t + 0.09, t + 0.3));
    assert!(shots(&out).is_empty());
}

#[test]
fn revolver_cocking_fires_without_rotating() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    // StartCocking: the cock animation sets Cocked and rotates one chamber.
    fa.on_command(serial, &[action, 8], &mut bank, 0.5).unwrap();
    let out = run(&mut fa, serial, &mut bank, 0.5, 2.0);
    assert!(fa.get(serial).unwrap().cocked());
    assert!(
        out.iter().any(|e| matches!(e, Effect::Rpc { payload, .. } if payload.first() == Some(&action) && payload.get(1) == Some(&1))),
        "RpcSetCockedTrue"
    );
    // A cocked shot does not rotate: chamber 0 was live after the cock rotation.
    let mut out = fa
        .on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, 2.0)
        .unwrap();
    out.extend(run(&mut fa, serial, &mut bank, 2.0, 2.3));
    assert_eq!(shots(&out).len(), 1);
    assert!(!fa.get(serial).unwrap().cocked(), "the hammer falls");
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 5);
}

#[test]
fn revolver_reload_withholds_and_refunds_on_holster() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_44CAL, 24u16)].into());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::StartingItem,
        0,
        &mut bank,
    );
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 6);
    assert_eq!(bank.ammo(item::AMMO_44CAL), 18);
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    // Fire three rounds.
    let mut t = 0.5;
    for _ in 0..3 {
        fa.on_command(serial, &[action, 7], &mut bank, t).unwrap();
        fa.on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, t + 0.09)
            .unwrap();
        run(&mut fa, serial, &mut bank, t + 0.09, t + 0.5);
        t += 0.5;
    }
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 3);
    // Reload: UnloadAllChambers refunds the 3 live rounds, the clip withholds 6, inserts 6.
    let reloader = tmpl.reloader_sync_id();
    fa.on_command(serial, &[reloader, 0], &mut bank, t).unwrap();
    let out = run(&mut fa, serial, &mut bank, t, t + 6.0);
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 6);
    assert_eq!(bank.ammo(item::AMMO_44CAL), 15, "24 - 6 loaded - 3 fired");
    assert!(
        out.iter().any(|e| matches!(e, Effect::Rpc { payload, .. } if payload.first() == Some(&reloader) && payload.get(1) == Some(&2))),
        "Stop at the end"
    );
    // A second reload withholds the clip; holstering mid-reload refunds it.
    fa.on_command(serial, &[action, 7], &mut bank, t + 6.0)
        .unwrap();
    fa.on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, t + 6.1)
        .unwrap();
    run(&mut fa, serial, &mut bank, t + 6.1, t + 6.5);
    fa.on_command(serial, &[reloader, 0], &mut bank, t + 6.5)
        .unwrap();
    // Run just past the withhold event (frame 93/60 ≈ 1.55 s) but before the insertion
    // (frame 134/60 ≈ 2.23 s): the clip holds the rounds, the cylinder is empty.
    run(&mut fa, serial, &mut bank, t + 6.5, t + 8.2);
    let before = bank.ammo(item::AMMO_44CAL);
    // The holster path refunds through the bank.
    let effects = fa.on_holstered_with_bank(serial, &mut bank);
    assert!(effects.iter().any(|e| matches!(e, Effect::AmmoChanged)));
    assert!(
        bank.ammo(item::AMMO_44CAL) > before,
        "withheld rounds return to the reserve"
    );
}

#[test]
fn revolver_roulette_spins_and_blocks_until_done() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let roulette = match &tmpl.archetype {
        sl_game::firearms::ArchetypeTemplate::Revolver(t) => t.roulette,
        _ => unreachable!(),
    };
    fa.on_command(serial, &[roulette], &mut bank, 0.5).unwrap();
    assert!(fa.get(serial).unwrap().busy());
    // The spin lasts 204 frames / 60 = 3.4 s.
    run(&mut fa, serial, &mut bank, 0.5, 3.0);
    assert!(fa.get(serial).unwrap().busy());
    run(&mut fa, serial, &mut bank, 3.0, 4.2);
    assert!(!fa.get(serial).unwrap().busy());
    // Ammo survives the spin.
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 6);
}

/// `CylinderAmmoModule.ClientProcessRpcTemplate` reads a serial from the payload only
/// when the AutosyncMessage envelope carries serial zero; an instance resync (the envelope
/// holds the real serial) must therefore pack the chambers right after the sync id, while
/// the new-player batch entry starts with its serial.
#[test]
fn revolver_chamber_sync_payload_matches_the_client_parser() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let cylinder = match &tmpl.archetype {
        sl_game::firearms::ArchetypeTemplate::Revolver(t) => t.cylinder,
        _ => unreachable!(),
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    // One double-action shot: chamber 0 discharges, the other five stay live.
    let out = fa
        .on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, 0.5)
        .unwrap();
    let syncs: Vec<&Vec<u8>> = out
        .iter()
        .filter_map(|e| match e {
            Effect::Rpc { payload, .. } if payload.first() == Some(&cylinder) => Some(payload),
            _ => None,
        })
        .collect();
    assert_eq!(syncs.len(), 1, "ServerResync after every shot");
    let payload = syncs[0];
    // Six chambers pack into two bytes (trailing empties cut); an embedded serial would
    // make the client read four bogus chambers.
    assert_eq!(payload.len(), 3, "sync id + two packed chamber bytes");
    assert_eq!(payload[1] & 0x03, 2, "chamber 0 discharged");
    assert_eq!((payload[1] >> 2) & 0x03, 1, "chamber 1 live");
    assert_eq!(payload[2] & 0x03, 1, "chamber 4 live");
    assert_eq!((payload[2] >> 2) & 0x03, 1, "chamber 5 live");

    // The new-player batch entry goes out under a zero envelope serial and DOES carry it.
    let batch = fa.new_player_sync();
    let entry = batch
        .iter()
        .find(|(_, t, p)| *t == item::GUN_REVOLVER && p.first() == Some(&cylinder))
        .expect("cylinder entry");
    assert_eq!(entry.0, 0, "zero envelope serial");
    assert_eq!(&entry.2[1..3], &serial.to_le_bytes(), "per-entry serial");
}

/// `DoubleActionModule.IsBusy` counts the cocking animation (`IsCocking`): a second
/// `StartCocking` is silently ignored and a reload request is rejected until it ends —
/// while `StartCocking` during the post-shot cooldown is still accepted, because
/// `AnyModuleBusy(this)` excludes the action module's own cooldown.
#[test]
fn revolver_cocking_blocks_other_actions_but_not_the_cooldown() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_44CAL, 24u16)].into());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    let reloader = tmpl.reloader_sync_id();
    // One round out first, so the later reload has room in the cylinder.
    fa.on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, 0.4)
        .unwrap();
    // A lagging client's cocking that races the post-shot cooldown still goes through.
    let out = fa
        .on_command(serial, &[action, 8], &mut bank, 0.45)
        .unwrap();
    assert!(
        out.iter().any(|e| matches!(e, Effect::Rpc { payload, .. } if payload.first() == Some(&action) && payload.get(1) == Some(&8))),
        "StartCocking accepted during the shot cooldown"
    );
    assert!(
        fa.get(serial).unwrap().busy(),
        "the cock job itself is busy"
    );
    // While the cock animation runs.
    let out = fa.on_command(serial, &[action, 8], &mut bank, 0.6).unwrap();
    assert!(out.is_empty(), "a second StartCocking is silently ignored");
    let out = fa
        .on_command(serial, &[reloader, 0], &mut bank, 0.7)
        .unwrap();
    assert!(
        out.iter().any(|e| matches!(e, Effect::Rpc { payload, .. } if payload.first() == Some(&reloader) && payload.get(1) == Some(&3))),
        "reload rejected while cocking"
    );
    run(&mut fa, serial, &mut bank, 0.7, 2.5);
    assert!(!fa.get(serial).unwrap().busy(), "the cock animation ended");
    let out = fa
        .on_command(serial, &[reloader, 0], &mut bank, 2.5)
        .unwrap();
    assert!(
        out.iter().any(|e| matches!(e, Effect::Rpc { payload, .. } if payload.first() == Some(&reloader) && payload.get(1) == Some(&0))),
        "reload accepted once idle"
    );
}

/// `LinearAdsModule.AllowAds` never consults `AnyModuleBusy`: aiming held through the
/// post-shot cooldown keeps the ads target, so no flip RPC goes out while cooling.
#[test]
fn revolver_aim_survives_the_shot_cooldown() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    let ads = tmpl
        .inaccuracy_tmpl
        .ads_sync_id
        .expect("revolver LinearAdsModule");
    fa.on_command(serial, &[ads, 1], &mut bank, 0.4).unwrap();
    run(&mut fa, serial, &mut bank, 0.4, 0.5);
    // Fire, then hold the aim through the whole 0.28 s post-shot cooldown.
    fa.on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, 0.5)
        .unwrap();
    let out = run(&mut fa, serial, &mut bank, 0.5, 1.0);
    assert!(
        out.iter().all(|e| !matches!(e, Effect::Rpc { .. })),
        "no ads flip while the cooldown runs"
    );
}

/// `DoubleActionModule` broadcasts its quiet clips: the trigger ratchet on `StartPulling`
/// and the cocking click on `StartCocking` (`AudioModule.PlayQuiet`, 5 m range).
#[test]
fn revolver_double_action_and_cocking_play_quiet_clips() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    let out = fa.on_command(serial, &[action, 7], &mut bank, 0.5).unwrap();
    assert!(
        out.iter()
            .any(|e| matches!(e, Effect::Audio(r) if r.range == 5.0)),
        "the double-action trigger ratchet"
    );
    let out = fa.on_command(serial, &[action, 8], &mut bank, 0.6).unwrap();
    assert!(
        out.iter()
            .any(|e| matches!(e, Effect::Audio(r) if r.range == 5.0)),
        "the cocking click"
    );
}

/// A reload accepted while the hammer is cocked first plays the decock chain (with its
/// quiet click); holstering during that chain still tells the clients to stop, because the
/// reloader has been `IsReloading` since the request was accepted.
#[test]
fn revolver_holster_during_the_reload_decock_sends_stop() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_44CAL, 24u16)].into());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    let reloader = tmpl.reloader_sync_id();
    // One round out, so a reload has room and the decock chain has a hammer to lower.
    fa.on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, 0.5)
        .unwrap();
    fa.on_command(serial, &[action, 8], &mut bank, 0.6).unwrap();
    run(&mut fa, serial, &mut bank, 0.6, 3.0);
    assert!(!fa.get(serial).unwrap().busy());
    assert!(fa.get(serial).unwrap().cocked());
    // Accepted while cocked: the decock click plays and the reload chains after it.
    let out = fa
        .on_command(serial, &[reloader, 0], &mut bank, 3.0)
        .unwrap();
    assert!(
        out.iter()
            .any(|e| matches!(e, Effect::Audio(r) if r.range == 5.0)),
        "the decock click"
    );
    let effects = fa.on_holstered_with_bank(serial, &mut bank);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc { payload, .. } if payload.first() == Some(&reloader) && payload.get(1) == Some(&2))),
        "Stop during the decock chain"
    );
}

/// The reload clip's event sounds (`PlayNormal` -> rev_reload) broadcast during the
/// reload job; the command itself adds no audio when the hammer is not cocked.
#[test]
fn revolver_reload_plays_the_clip_event_sounds() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_REVOLVER).expect("revolver").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_44CAL, 24u16)].into());
    let serial = 7;
    fa.on_added(
        serial,
        item::GUN_REVOLVER,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let action = tmpl.action_sync_id();
    let reloader = tmpl.reloader_sync_id();
    // One round out, then a plain (uncocked) reload.
    fa.on_command(serial, &backtrack_cmd(action, Some(6)), &mut bank, 0.5)
        .unwrap();
    run(&mut fa, serial, &mut bank, 0.5, 1.0);
    let out = fa
        .on_command(serial, &[reloader, 0], &mut bank, 1.0)
        .unwrap();
    assert!(
        out.iter().all(|e| !matches!(e, Effect::Audio(_))),
        "a plain reload adds no command-level audio"
    );
    let out = run(&mut fa, serial, &mut bank, 1.0, 4.5);
    assert!(
        out.iter()
            .filter(|e| matches!(e, Effect::Audio(r) if r.range == 12.0))
            .count()
            >= 1,
        "the reload clip's ratchets broadcast at the normal range"
    );
}

/// The shotgun's clip audio: the first-draw pickup clip announces its PumpIn/PumpOut
/// (`PlayNormal`) while the pickup job runs its animation events.
#[test]
fn shotgun_clip_audio_follows_the_animation_events() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_12GAUGE, 49u16)].into());
    let serial = 9;
    fa.on_added(
        serial,
        item::GUN_SHOTGUN,
        AddReason::StartingItem,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    let out = run(&mut fa, serial, &mut bank, 0.0, 2.5);
    assert!(
        out.iter()
            .filter(|e| matches!(e, Effect::Audio(r) if r.range == 12.0))
            .count()
            >= 2,
        "the pickup clip's pump sounds broadcast at the normal range"
    );
}

/// `LinearAdsModule.AllowAds` ignores the pump cycle and the shot cooldown: aiming held
/// through a shot and its scheduled pump keeps the ads target — no flip-off RPC while
/// they run (only the toggleable reloader's reload/unload blocks aiming).
#[test]
fn shotgun_aim_survives_the_pump_and_cooldown() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_SHOTGUN).expect("shotgun").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_12GAUGE, 49u16)].into());
    let serial = 9;
    fa.on_added(
        serial,
        item::GUN_SHOTGUN,
        AddReason::StartingItem,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    run(&mut fa, serial, &mut bank, 0.0, 2.5);
    assert_eq!(fa.get(serial).unwrap().chambered(), 2);
    let action = tmpl.action_sync_id();
    let ads = tmpl
        .inaccuracy_tmpl
        .ads_sync_id
        .expect("shotgun LinearAdsModule");
    fa.on_command(serial, &[ads, 1], &mut bank, 2.5).unwrap();
    run(&mut fa, serial, &mut bank, 2.5, 2.6);
    // Fire both barrels, then hold the aim through the cooldowns and the scheduled pump
    // cycle (the pump schedules once the hammer is uncocked).
    fa.on_command(serial, &backtrack_cmd(action, None), &mut bank, 2.6)
        .unwrap();
    run(&mut fa, serial, &mut bank, 2.6, 2.8);
    fa.on_command(serial, &backtrack_cmd(action, None), &mut bank, 2.8)
        .unwrap();
    let out = run(&mut fa, serial, &mut bank, 2.8, 4.5);
    assert_eq!(fa.get(serial).unwrap().chambered(), 2, "the pump cycled");
    // An ads flip-off RPC is [sync id][negative f32]: the sign bit sits in the last byte.
    let flip_offs = out
        .iter()
        .filter(|e| {
            matches!(e, Effect::Rpc { payload, .. }
                if payload.first() == Some(&ads) && payload.len() == 5 && payload[4] & 0x80 != 0)
        })
        .count();
    assert_eq!(flip_offs, 0, "no ads flip while the pump and cooldown run");
}

#[test]
fn shotgun_pumps_loads_and_fires_per_barrel() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_SHOTGUN).expect("shotgun").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_12GAUGE, 49u16)].into());
    let serial = 9;
    fa.on_added(
        serial,
        item::GUN_SHOTGUN,
        AddReason::StartingItem,
        0,
        &mut bank,
    );
    assert_eq!(
        fa.get(serial).unwrap().magazine_ammo() + fa.get(serial).unwrap().chambered(),
        14
    );
    assert_eq!(bank.ammo(item::AMMO_12GAUGE), 35);
    fa.on_equipped(serial, 0.0);
    // The first-draw pump chambers two shells (DBB_pickup, 1.92 s).
    run(&mut fa, serial, &mut bank, 0.0, 2.5);
    let f = fa.get(serial).unwrap();
    assert_eq!(f.chambered(), 2);
    assert_eq!(f.magazine_ammo(), 12);
    assert!(f.cocked());
    let action = tmpl.action_sync_id();
    // Two trigger pulls fire one barrel each; then the pump schedules and chambers again.
    let mut t = 2.5;
    let mut total_shots = 0;
    for _ in 0..2 {
        fa.on_command(serial, &backtrack_cmd(action, None), &mut bank, t)
            .unwrap();
        let out = run(&mut fa, serial, &mut bank, t, t + 0.2);
        let fired = shots(&out);
        assert_eq!(fired.len(), 1);
        assert!(matches!(fired[0].kind, ShotKind::Buckshot(_)));
        assert_eq!(fired[0].bullets, 1, "one barrel per pull");
        total_shots += 1;
        t += 0.2;
    }
    // The scheduled pump runs after the cooldown and chambers two more.
    let out = run(&mut fa, serial, &mut bank, t, t + 1.5);
    let _ = out;
    assert_eq!(fa.get(serial).unwrap().chambered(), 2);
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 10);
    assert_eq!(total_shots, 2);
}

#[test]
fn shotgun_shell_reload_is_staged_and_cancellable() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_SHOTGUN).expect("shotgun").clone();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_12GAUGE, 20u16)].into());
    let serial = 9;
    fa.on_added(
        serial,
        item::GUN_SHOTGUN,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    // Admin give: the tube is full (14), no reserve spent. Drain the tube by hand:
    // fire everything through pulls and pumps.
    fa.on_equipped(serial, 0.0);
    run(&mut fa, serial, &mut bank, 0.0, 2.5);
    let action = tmpl.action_sync_id();
    let reloader = tmpl.reloader_sync_id();
    let mut t = 2.5;
    for _ in 0..14 {
        fa.on_command(serial, &backtrack_cmd(action, None), &mut bank, t)
            .unwrap();
        run(&mut fa, serial, &mut bank, t, t + 1.2);
        t += 1.2;
    }
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 0);
    assert_eq!(fa.get(serial).unwrap().chambered(), 0);
    // Reload: shells load one/two at a time; cancel mid-way keeps what was inserted.
    fa.on_command(serial, &[reloader, 0], &mut bank, t).unwrap();
    assert!(fa.get(serial).unwrap().busy());
    run(&mut fa, serial, &mut bank, t, t + 2.0);
    let loaded = fa.get(serial).unwrap().magazine_ammo();
    assert!(loaded > 0 && loaded < 14, "staged loading: {loaded}");
    // The client cancels with header Stop (Shoot/Zoom press).
    fa.on_command(serial, &[reloader, 2], &mut bank, t + 2.0)
        .unwrap();
    run(&mut fa, serial, &mut bank, t + 2.0, t + 2.5);
    assert!(!fa.get(serial).unwrap().busy());
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), loaded);
    assert_eq!(
        bank.ammo(item::AMMO_12GAUGE) as i32 + loaded,
        20,
        "no shells lost or duplicated"
    );
    // Immediately after a cancel the reloader ignores requests for 0.7 s.
    fa.on_command(serial, &[reloader, 0], &mut bank, t + 2.1)
        .unwrap();
    assert!(!fa.get(serial).unwrap().busy());
    fa.on_command(serial, &[reloader, 0], &mut bank, t + 2.9)
        .unwrap();
    assert!(fa.get(serial).unwrap().busy());
    run(&mut fa, serial, &mut bank, t + 2.9, t + 12.0);
    assert_eq!(
        fa.get(serial).unwrap().magazine_ammo() + fa.get(serial).unwrap().chambered(),
        14
    );
    assert_eq!(bank.ammo(item::AMMO_12GAUGE), 6);
}

#[test]
fn shotgun_cancel_empty_reload_chambers_loaded_shells() {
    let templates = templates().expect("missing shotgun fixtures");
    let tmpl = templates.get(item::GUN_SHOTGUN).unwrap().clone();
    let (action, reloader) = (tmpl.action_sync_id(), tmpl.reloader_sync_id());
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_12GAUGE, 20u16)].into());
    let serial = 91;
    fa.on_added(
        serial,
        item::GUN_SHOTGUN,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    run(&mut fa, serial, &mut bank, 0.0, 2.5);
    let mut t = 2.5;
    for _ in 0..14 {
        fa.on_command(serial, &backtrack_cmd(action, None), &mut bank, t)
            .unwrap();
        run(&mut fa, serial, &mut bank, t, t + 1.2);
        t += 1.2;
    }
    assert_eq!(fa.get(serial).unwrap().chambered(), 0);
    fa.on_command(serial, &[reloader, 0], &mut bank, t).unwrap();
    run(&mut fa, serial, &mut bank, t, t + 1.5);
    assert!(fa.get(serial).unwrap().magazine_ammo() > 0);
    t += 1.5;
    fa.on_command(serial, &[reloader, 2], &mut bank, t).unwrap();
    run(&mut fa, serial, &mut bank, t, t + 3.0);
    assert!(
        fa.get(serial).unwrap().chambered() > 0,
        "reload end should trigger the pump"
    );
    t += 3.0;
    fa.on_command(serial, &backtrack_cmd(action, None), &mut bank, t)
        .unwrap();
    assert!(!shots(&fa.update(serial, &mut bank, t)).is_empty());
}

#[test]
fn shotgun_two_shell_reload_follows_animator_state_speed() {
    let Some(templates) = templates() else {
        return;
    };
    let tmpl = templates.get(item::GUN_SHOTGUN).expect("shotgun").clone();
    let reloader = tmpl.reloader_sync_id();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_12GAUGE, 20u16)].into());
    let serial = 90;
    fa.on_added(
        serial,
        item::GUN_SHOTGUN,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    run(&mut fa, serial, &mut bank, 0.0, 2.5);
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 12);
    fa.on_command(serial, &[reloader, 0], &mut bank, 2.5)
        .unwrap();
    // DBB_reloadStart: 0.56 s, then DBB_loadTwo inserts at 0.48 and 0.88 s;
    // both Animator states run at 1.2 times the reload multiplier.
    run(&mut fa, serial, &mut bank, 2.5, 3.42);
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 13);
    run(&mut fa, serial, &mut bank, 3.42, 3.82);
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 14);
    run(&mut fa, serial, &mut bank, 3.82, 4.35);
    assert!(
        !fa.get(serial).unwrap().busy(),
        "loadTwo must exit at the Animator's 0.8 normalized time"
    );
}

#[test]
fn shotgun_rejects_duplicate_reload_without_stopping_active_reload() {
    // AnimatorReloaderModuleBase.ReloaderMessageHeader.
    const RELOAD: u8 = 0;
    const STOP: u8 = 2;
    const REQUEST_REJECTED: u8 = 3;

    let Some(templates) = templates() else {
        return;
    };
    let reloader = templates
        .get(item::GUN_SHOTGUN)
        .expect("regenerate items.json: shotgun template missing")
        .reloader_sync_id();
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_12GAUGE, 20u16)].into());
    let serial = 9;
    fa.on_added(
        serial,
        item::GUN_SHOTGUN,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    run(&mut fa, serial, &mut bank, 0.0, 2.5);

    let reload = [reloader, RELOAD];
    fa.on_command(serial, &reload, &mut bank, 2.5).unwrap();
    assert!(fa.get(serial).unwrap().busy());
    let duplicate = fa.on_command(serial, &reload, &mut bank, 2.6).unwrap();
    assert!(duplicate.iter().any(|effect| matches!(effect,
        Effect::Rpc { payload, .. } if payload == &[reloader, REQUEST_REJECTED])));
    assert!(
        duplicate.iter().all(|effect| !matches!(effect,
        Effect::Rpc { payload, .. } if payload == &[reloader, STOP])),
        "a rejected request must not cancel the existing shotgun reload"
    );
    run(&mut fa, serial, &mut bank, 2.6, 12.0);
    assert!(!fa.get(serial).unwrap().busy());
}

#[test]
fn shotgun_ammo_survives_drop_and_late_join() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank([(item::AMMO_12GAUGE, 20u16)].into());
    let serial = 9;
    fa.on_added(
        serial,
        item::GUN_SHOTGUN,
        AddReason::StartingItem,
        0,
        &mut bank,
    );
    fa.on_equipped(serial, 0.0);
    run(&mut fa, serial, &mut bank, 0.0, 2.5);
    let before = fa.new_player_sync();
    fa.on_holstered(serial);
    let effects = fa.resync(serial);
    assert!(!effects.is_empty());
    assert_eq!(
        fa.new_player_sync(),
        before,
        "late join and owner transfer see identical state"
    );
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), 12);
    assert_eq!(fa.get(serial).unwrap().chambered(), 2);
}

#[test]
fn autosync_wire_round_trip_for_new_archetypes() {
    // The AutosyncMessage envelope is shared; verify a revolver command payload survives it.
    let cmd = backtrack_cmd(0, Some(6));
    let mut w = NetworkWriter::new();
    write_autosync(&mut w, 7, item::GUN_REVOLVER, &cmd);
    let (serial, item_type, data) = sl_game::firearms::read_autosync(w.as_bytes()).unwrap();
    assert_eq!((serial, item_type), (7, item::GUN_REVOLVER));
    assert_eq!(data, cmd);
}
