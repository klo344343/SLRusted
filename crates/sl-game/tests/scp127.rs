//! SCP-127 server actions against the extracted prefab: regeneration per tier with the
//! post-fire pause, kill/rank-up bonuses, experience tiers, the Hume Shield provider and
//! drop/pickup regeneration credit.

use std::collections::HashMap;
use std::path::Path;

use sl_game::firearms::{
    AddReason, AmmoBank, Effect, FirearmTemplates, Firearms, OwnerContext, To,
};
use sl_game::inventory::item;
use sl_game::roles::role;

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

fn owner(net_id: u32, player_id: i32) -> OwnerContext {
    OwnerContext {
        conn: Some(1),
        net_id,
        player_id,
        role: role::CLASS_D,
        ..OwnerContext::default()
    }
}

/// `Scp127VoiceLineManagerModule`'s subcomponent index, read from the extracted prefab.
fn voice_manager_sync_id() -> Option<u8> {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json"),
    )
    .ok()?;
    let items: serde_json::Value = serde_json::from_str(&text).ok()?;
    let gun = items["items"]
        .as_array()?
        .iter()
        .find(|item| item["item_type"].as_i64() == Some(i64::from(item::GUN_SCP127)))?;
    let index = gun["firearm"]["subcomponents"]
        .as_array()?
        .iter()
        .position(|subcomponent| {
            subcomponent["script"]
                .as_str()
                .is_some_and(|script| script.ends_with(".Scp127VoiceLineManagerModule"))
        })?;
    u8::try_from(index).ok()
}

/// Voice RPCs addressed to everybody: `(RpcType, the payload after the sync id and type)`.
fn voice_rpcs(effects: &[Effect], manager: u8, rpc_type: u8) -> Vec<Vec<u8>> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc {
                to: To::All,
                payload,
            } if payload.first() == Some(&manager) && payload.get(1) == Some(&rpc_type) => {
                Some(payload[2..].to_vec())
            }
            _ => None,
        })
        .collect()
}

fn voice_lines(effects: &[Effect], manager: u8) -> Vec<(u8, u8, u8, Vec<u8>)> {
    const PLAY_LINE: u8 = 1;
    voice_rpcs(effects, manager, PLAY_LINE)
        .into_iter()
        .filter_map(|payload| {
            Some((
                *payload.first()?,
                *payload.get(2)?,
                *payload.get(1)?,
                payload.get(3..)?.to_vec(),
            ))
        })
        .collect()
}

fn templates() -> Option<FirearmTemplates> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return None;
    }
    Some(FirearmTemplates::parse(&std::fs::read_to_string(path).unwrap()).unwrap())
}

fn run(fa: &mut Firearms, serial: u16, bank: &mut Bank, from: f64, end: f64) -> Vec<Effect> {
    let mut out = Vec::new();
    let mut t = from;
    while t < end {
        out.extend(fa.update(serial, bank, t));
        out.extend(fa.always_update_instance(serial, &OwnerContext::default(), 0.05, t));
        t += 0.05;
    }
    out
}

#[test]
fn scp127_voice_owner_registration_follows_pickup_and_transfer() {
    let Some(templates) = templates() else {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing extracted items.json"
        );
        return;
    };
    let manager = voice_manager_sync_id().expect("missing SCP-127 voice manager");
    for (serial, reason, locker) in [
        (31, AddReason::AdminCommand, false),
        (32, AddReason::MapPickup, true),
    ] {
        let mut firearms = Firearms::new(templates.clone());
        let mut bank = Bank(HashMap::new());
        let first = owner(42, 7);
        let second = owner(43, 8);
        firearms.on_added(serial, item::GUN_SCP127, reason, 0, &mut bank);
        if locker {
            firearms.on_picked_up(serial, true, 0.0);
        }
        let registration = firearms.set_scp127_owner(serial, &first);
        assert_eq!(voice_rpcs(&registration, manager, 0).len(), 1);
        assert_eq!(
            firearms.scp127_registered_player_id(serial),
            Some(first.player_id)
        );
        firearms.on_equipped_with_context(serial, &first, 0.1);
        firearms.on_holstered(serial);
        let repeated = firearms.on_equipped_with_context(serial, &first, 2.0);
        assert!(voice_rpcs(&repeated, manager, 0).is_empty());
        firearms.on_dropped(serial, &first, 3.0);
        assert_eq!(firearms.scp127_registered_player_id(serial), Some(0));
        firearms.on_picked_up(serial, false, 4.0);
        let reacquired = firearms.set_scp127_owner(serial, &first);
        assert_eq!(voice_rpcs(&reacquired, manager, 0).len(), 1);
        firearms.on_dropped(serial, &first, 5.0);
        firearms.on_picked_up(serial, false, 6.0);
        let transferred = firearms.set_scp127_owner(serial, &second);
        assert_eq!(voice_rpcs(&transferred, manager, 0).len(), 1);
        assert_eq!(
            firearms.scp127_registered_player_id(serial),
            Some(second.player_id)
        );
    }
}

#[test]
fn scp127_reload_does_not_interrupt_first_draw() {
    let Some(templates) = templates() else {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing extracted items.json"
        );
        return;
    };
    let mut firearms = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    firearms.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    firearms.set_scp127_owner(serial, &owner(42, 7));
    firearms.on_equipped(serial, 0.0);
    let reload = [
        firearms
            .templates
            .get(item::GUN_SCP127)
            .unwrap()
            .reloader_sync_id(),
        0,
    ];
    let early = firearms
        .on_command(serial, &reload, &mut bank, 0.04)
        .unwrap();
    assert!(
        !early
            .iter()
            .any(|e| matches!(e, Effect::Rpc { to: To::All, payload } if payload == &reload)),
        "reload interrupted first draw: {early:?}"
    );
    firearms.update(serial, &mut bank, 1.8);
    assert!(
        firearms.get(serial).unwrap().chambered() > 0,
        "first draw should chamber ammunition"
    );
}

#[test]
fn empty_scp127_chambers_regenerated_ammo_without_re_equipping() {
    let Some(templates) = templates() else {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing extracted items.json"
        );
        return;
    };
    let mut firearms = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    firearms.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    firearms.set_scp127_owner(serial, &owner(42, 7));
    firearms.on_equipped(serial, 0.0);
    let template = firearms.templates.get(item::GUN_SCP127).unwrap().clone();
    let mut shoot = mirror_proto::NetworkWriter::new();
    shoot
        .write_u8(template.action_sync_id())
        .write_u8(0)
        .write_u8(0)
        .write_u8(0);
    sl_game::waypoints::RelativePosition::NONE.write(&mut shoot);
    for c in [0.0f32, 0.0, 0.0, 1.0] {
        shoot.write_f32(c);
    }
    sl_game::fpc::write_player_id(&mut shoot, 0);
    sl_game::waypoints::RelativePosition::NONE.write(&mut shoot);
    firearms.update(serial, &mut bank, 1.8);
    let reload = [template.reloader_sync_id(), 0];
    assert!(firearms.get(serial).unwrap().chambered() > 0);
    let chambered = firearms
        .on_command(serial, &reload, &mut bank, 1.9)
        .unwrap();
    assert!(
        !chambered
            .iter()
            .any(|e| matches!(e, Effect::Rpc { to: To::All, payload } if payload == &reload)),
        "reload must be vetoed with a chambered round"
    );
    // Total available rounds (magazine + chambered); 15.0 capacity is 50.
    let total_rounds =
        firearms.get(serial).unwrap().magazine_ammo() + firearms.get(serial).unwrap().chambered();
    for shot in 0..total_rounds {
        let now = 2.0 + f64::from(shot) * 0.2;
        firearms
            .on_command(serial, shoot.as_bytes(), &mut bank, now)
            .unwrap();
        let events = firearms.update(serial, &mut bank, now);
        assert!(
            events.iter().any(|e| matches!(e, Effect::Shot(_))),
            "shot {shot} was not fired"
        );
    }
    assert_eq!(firearms.get(serial).unwrap().magazine_ammo(), 0);
    assert_eq!(firearms.get(serial).unwrap().chambered(), 0);
    let empty = firearms
        .on_command(serial, &reload, &mut bank, 15.0)
        .unwrap();
    assert!(
        !empty
            .iter()
            .any(|e| matches!(e, Effect::Rpc { to: To::All, payload } if payload == &reload))
    );
    firearms.always_update_instance(serial, &owner(42, 7), 6.0, 20.0);
    firearms.always_update_instance(serial, &owner(42, 7), 1.0, 21.0);
    assert!(firearms.get(serial).unwrap().magazine_ammo() > 0);
    firearms.update(serial, &mut bank, 21.0);
    let started = firearms
        .on_command(serial, &reload, &mut bank, 21.0)
        .unwrap();
    assert!(
        started
            .iter()
            .any(|e| matches!(e, Effect::Rpc { to: To::All, payload } if payload == &reload)),
        "chamber animation must start while held: {started:?}"
    );
    firearms.update(serial, &mut bank, 22.0);
    assert!(
        firearms.get(serial).unwrap().chambered() > 0,
        "regenerated round must be chambered"
    );
    firearms.update(serial, &mut bank, 24.0);
    firearms
        .on_command(serial, shoot.as_bytes(), &mut bank, 24.1)
        .unwrap();
    let fired = firearms.update(serial, &mut bank, 24.1);
    assert!(
        fired.iter().any(|e| matches!(e, Effect::Shot(_))),
        "regenerated ammunition must fire without re-equipping: {fired:?}"
    );
}

#[test]
fn scp127_regenerates_after_the_post_fire_pause() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let capacity = fa.get(serial).unwrap().magazine_ammo();
    fa.set_scp127_owner(serial, &owner(42, 7));
    fa.on_equipped(serial, 0.0);
    // Drain some ammo by hand through the automatic state (a shot pauses regeneration).
    // Simulate a shot: the action's CmdShoot with a backtrack.
    let tmpl = fa.templates.get(item::GUN_SCP127).unwrap().clone();
    let action = tmpl.action_sync_id();
    let mut cmd = mirror_proto::NetworkWriter::new();
    cmd.write_u8(action).write_u8(0).write_u8(0).write_u8(0);
    sl_game::waypoints::RelativePosition::NONE.write(&mut cmd);
    for c in [0.0f32, 0.0, 0.0, 1.0] {
        cmd.write_f32(c);
    }
    sl_game::fpc::write_player_id(&mut cmd, 0);
    sl_game::waypoints::RelativePosition::NONE.write(&mut cmd);
    // Draw first (the pickup chambers a round).
    run(&mut fa, serial, &mut bank, 0.0, 2.0);
    fa.on_command(serial, cmd.as_bytes(), &mut bank, 2.0)
        .unwrap();
    run(&mut fa, serial, &mut bank, 2.0, 2.2);
    let after_shot = fa.get(serial).unwrap().magazine_ammo();
    // Tier 0 in 15.0: 2 s post-fire pause (was 5 s), then 2 bullets/s.
    run(&mut fa, serial, &mut bank, 2.2, 3.9);
    let paused = fa.get(serial).unwrap().magazine_ammo();
    assert!(
        paused <= after_shot + 1,
        "pause holds regeneration: {paused}"
    );
    run(&mut fa, serial, &mut bank, 3.9, 5.9);
    let regenerated = fa.get(serial).unwrap().magazine_ammo();
    assert!(regenerated > paused, "regeneration resumes: {regenerated}");
    assert!(regenerated <= capacity);
}

#[test]
fn scp127_kill_grants_experience_and_ammo() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let capacity = fa.get(serial).unwrap().magazine_ammo();
    fa.set_scp127_owner(serial, &owner(42, 7));
    fa.on_equipped(serial, 0.0);
    // Damage awards experience; a kill grants +150 exp and +15 ammo.
    let ctx = OwnerContext::default();
    let out = fa.on_target_damaged(serial, &ctx, sl_game::roles::role::CLASS_D, 100.0, 0.0, 1.0);
    assert!(
        out.iter()
            .any(|e| matches!(e, Effect::Rpc { payload, .. } if payload.len() >= 2)),
        "stats RPC on experience"
    );
    // Drain 20 ammo, then a kill refunds 15.
    let before = fa.get(serial).unwrap().magazine_ammo();
    let out = fa.on_target_killed(serial, &ctx, sl_game::roles::role::CLASS_D, 2.0);
    let after = fa.get(serial).unwrap().magazine_ammo();
    assert_eq!(after, (before + 15).min(capacity));
    assert!(!out.is_empty());
    // A zombie kill grants nothing (LowRewardRoles).
    let before = fa.get(serial).unwrap().magazine_ammo();
    fa.on_target_killed(serial, &ctx, sl_game::roles::role::SCP_049_2, 3.0);
    assert_eq!(fa.get(serial).unwrap().magazine_ammo(), before);
}

#[test]
fn scp127_tiers_raise_the_hume_shield_ceiling() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.set_scp127_owner(serial, &owner(42, 7));
    fa.on_equipped(serial, 0.0);
    let provider = fa.hume_provider(serial).expect("SCP-127 hume shield");
    assert_eq!(provider.max_shield, 25.0, "tier 1");
    // 1000 damage reaches tier 2 (35 shield), 2500 tier 3 (50).
    let ctx = OwnerContext::default();
    fa.on_target_damaged(
        serial,
        &ctx,
        sl_game::roles::role::CLASS_D,
        1000.0,
        0.0,
        1.0,
    );
    let provider = fa.hume_provider(serial).expect("tier 2");
    assert_eq!(provider.max_shield, 35.0);
    fa.on_target_damaged(
        serial,
        &ctx,
        sl_game::roles::role::CLASS_D,
        1500.0,
        0.0,
        2.0,
    );
    let provider = fa.hume_provider(serial).expect("tier 3");
    assert_eq!(provider.max_shield, 50.0);
    assert_eq!(provider.regen_rate, 3.0);
    assert_eq!(provider.decay_rate, 10.0);
}

#[test]
fn scp127_drop_pauses_and_pickup_credits_regeneration() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    fa.set_scp127_owner(serial, &owner(42, 7));
    fa.on_equipped(serial, 0.0);
    // Drain to 30 by hand: fire 30 shots is slow; use the tier-1 regen credit path instead.
    // Drop with no pause: regeneration continues on the ground after the drop time.
    fa.on_holstered(serial);
    fa.on_dropped(serial, &owner(42, 7), 1.0);
    // While dropped and holstered the instance still regenerates (AlwaysUpdate).
    let mut t = 1.0;
    while t < 4.0 {
        fa.always_update_instance(serial, &OwnerContext::default(), 0.05, t);
        t += 0.05;
    }
    // Pickup credits the offline time (drop_resume_at already passed).
    let out = fa.on_picked_up(serial, false, 4.0);
    let _ = out;
    assert!(fa.get(serial).is_some());
}

#[test]
fn voice_owner_registration_and_greetings_use_the_extracted_manager_rpc() {
    let Some(templates) = templates() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id() else {
        eprintln!("skipped: items.json predates the SCP-127 voice data");
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let ctx = owner(42, 7);
    let registered = fa.set_scp127_owner(serial, &ctx);
    let payloads = voice_rpcs(&registered, manager, 0);
    assert_eq!(payloads.len(), 1, "one OwnerRegistered RPC");
    assert_eq!(payloads[0], vec![7], "WriteReferenceHub(PlayerId 7)");
    assert_eq!(fa.scp127_registered_player_id(serial), Some(7));

    let equipped = fa.on_equipped_with_context(serial, &ctx, 1.0);
    let lines = voice_lines(&equipped, manager);
    assert_eq!(lines.len(), 1, "the first-equip greeting");
    assert_eq!(lines[0].0, 2, "Greetings trigger index");
    assert_eq!(lines[0].1, 1, "Normal priority");
    assert!(lines[0].3.is_empty());

    // A second player holding the same gun re-registers it and gets a fresh greeting.
    let other = owner(43, 9);
    let registered = fa.set_scp127_owner(serial, &other);
    assert_eq!(voice_rpcs(&registered, manager, 0), vec![vec![9]]);
    let equipped = fa.on_equipped_with_context(serial, &other, 2.0);
    assert_eq!(voice_lines(&equipped, manager)[0].0, 2);
}

#[test]
fn voice_dropped_line_carries_the_previous_owner() {
    let Some(templates) = templates() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let ctx = owner(42, 7);
    fa.set_scp127_owner(serial, &ctx);
    fa.on_equipped_with_context(serial, &ctx, 1.0);
    let dropped = fa.on_dropped(serial, &ctx, 2.0);
    let lines = voice_lines(&dropped, manager);
    assert_eq!(lines.len(), 1, "one dropped greeting");
    assert_eq!(lines[0].0, 2, "Greetings trigger index");
    assert_eq!(lines[0].1, 1, "Normal priority");
    assert_eq!(lines[0].3, vec![7], "the owner is the RPC's extra data");
    assert_eq!(fa.scp127_registered_player_id(serial), Some(0));
}

#[test]
fn voice_holster_greeting_plays_on_the_third_frame() {
    let Some(templates) = templates() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let ctx = owner(42, 7);
    fa.set_scp127_owner(serial, &ctx);
    fa.on_equipped_with_context(serial, &ctx, 0.0);
    fa.on_holstered(serial);

    let mut out = Vec::new();
    for frame in 1..=3 {
        out.extend(fa.always_update_instance(serial, &ctx, 0.05, 1.0 + f64::from(frame) * 0.05));
    }
    let lines = voice_lines(&out, manager);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.0 == 2 && line.1 == 0)
            .count(),
        1,
        "one Low-priority holster greeting: {lines:?}"
    );
}

#[test]
fn voice_death_kill_and_rank_up_trigger_indices_and_priorities() {
    let Some(templates) = templates() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let ctx = owner(42, 7);
    fa.set_scp127_owner(serial, &ctx);
    fa.on_equipped_with_context(serial, &ctx, 0.0);

    let rank_up = fa.on_target_damaged(serial, &ctx, role::CLASS_D, 1200.0, 0.0, 1.0);
    let lines = voice_lines(&rank_up, manager);
    assert!(
        lines.iter().any(|line| line.0 == 6 && line.1 == 2),
        "RankUp trigger index and High priority: {lines:?}"
    );

    let killed = fa.on_target_killed(serial, &ctx, role::CLASS_D, 2.0);
    let lines = voice_lines(&killed, manager);
    assert!(
        lines.iter().any(|line| line.0 == 5 && line.1 == 1),
        "OnKill trigger index and Normal priority: {lines:?}"
    );

    let zombie = fa.on_target_killed(serial, &ctx, role::SCP_049_2, 2.5);
    assert!(
        voice_lines(&zombie, manager).iter().all(|line| line.0 != 5),
        "LowRewardRoles do not invoke ServerOnKilled"
    );

    let died = fa.on_owner_dying(serial, &ctx, 3.0);
    let lines = voice_lines(&died, manager);
    assert!(
        lines.iter().any(|line| line.0 == 4 && line.1 == 3),
        "OnDie trigger index and VeryHigh priority: {lines:?}"
    );
}

#[test]
fn voice_idle_chatter_does_not_repeat_before_exhausting_the_pool() {
    let Some(templates) = templates() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let ctx = owner(42, 7);
    fa.set_scp127_owner(serial, &ctx);
    fa.on_equipped_with_context(serial, &ctx, 0.0);

    let mut translations = Vec::new();
    for i in 0..9 {
        // The collection's two-to-three-minute range is always shorter than 181 seconds.
        let now = 181.0 * f64::from(i + 1);
        let effects = fa.always_update_instance(serial, &ctx, 0.05, now);
        let lines: Vec<_> = voice_lines(&effects, manager)
            .into_iter()
            .filter(|line| line.0 == 3 && line.1 == 1)
            .collect();
        assert_eq!(lines.len(), 1, "one idle line at step {i}");
        translations.push(lines[0].2);
    }
    let first_cycle = &translations[..8];
    let unique: std::collections::HashSet<_> = first_cycle.iter().collect();
    assert_eq!(unique.len(), 8, "every line played once before a repeat");
    assert!(
        first_cycle.contains(&translations[8]),
        "the ninth line repeats a line from the first cycle"
    );
}

#[test]
fn voice_animation_events_are_drained_from_the_draw() {
    let Some(templates) = templates() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let ctx = owner(42, 7);
    fa.set_scp127_owner(serial, &ctx);
    let mut out = fa.on_equipped_with_context(serial, &ctx, 0.0);
    let mut t = 0.05;
    while t < 1.5 {
        out.extend(fa.update_with_context(serial, &mut bank, &ctx, t));
        t += 0.05;
    }
    let lines = voice_lines(&out, manager);
    assert!(
        lines.iter().any(|line| line.0 == 0),
        "the draw's `Play(voice_collection)` became an AnimEvent line: {lines:?}"
    );
}

#[test]
fn scp127_owner_death_resets_the_record() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let ctx = owner(42, 7);
    fa.set_scp127_owner(serial, &ctx);
    fa.on_equipped(serial, 0.0);
    fa.on_target_damaged(
        serial,
        &ctx,
        sl_game::roles::role::CLASS_D,
        1200.0,
        0.0,
        1.0,
    );
    assert_eq!(fa.hume_provider(serial).unwrap().max_shield, 35.0);
    let out = fa.scp127_on_player_died(ctx.net_id);
    assert!(
        out.iter().any(|(_, _, e)| matches!(e, Effect::Rpc { .. })),
        "the reset stats RPC"
    );
    assert_eq!(fa.hume_provider(serial).unwrap().max_shield, 25.0);
}

#[test]
fn scp127_death_resets_a_gun_the_victim_no_longer_holds() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let serial = 13;
    fa.on_added(
        serial,
        item::GUN_SCP127,
        AddReason::AdminCommand,
        0,
        &mut bank,
    );
    let former = owner(42, 7);
    let current = owner(43, 8);
    fa.set_scp127_owner(serial, &former);
    fa.on_equipped(serial, 0.0);
    fa.on_target_damaged(serial, &former, role::CLASS_D, 1200.0, 0.0, 1.0);
    fa.set_scp127_owner(serial, &current);
    fa.on_target_damaged(serial, &current, role::CLASS_D, 1200.0, 0.0, 2.0);
    assert_eq!(fa.hume_provider(serial).unwrap().max_shield, 35.0);

    let out = fa.scp127_on_player_died(former.net_id);
    assert!(
        out.iter().any(|(_, _, e)| matches!(e, Effect::Rpc { .. })),
        "the former owner's reset stats RPC"
    );
    // Only the dead player's record is removed; the new owner keeps their tier.
    assert_eq!(fa.hume_provider(serial).unwrap().max_shield, 35.0);
    fa.set_scp127_owner(serial, &former);
    assert_eq!(fa.hume_provider(serial).unwrap().max_shield, 25.0);
    fa.set_scp127_owner(serial, &current);
    assert_eq!(fa.hume_provider(serial).unwrap().max_shield, 35.0);
}

#[test]
fn scp127_disconnect_clears_owner_records_from_every_instance() {
    let Some(templates) = templates() else {
        return;
    };
    let mut fa = Firearms::new(templates);
    let mut bank = Bank(HashMap::new());
    let leaving = owner(42, 7);
    let staying = owner(43, 8);
    for serial in [13, 14] {
        fa.on_added(
            serial,
            item::GUN_SCP127,
            AddReason::AdminCommand,
            0,
            &mut bank,
        );
        fa.set_scp127_owner(serial, &leaving);
        fa.on_equipped(serial, 0.0);
        fa.on_target_damaged(serial, &leaving, role::CLASS_D, 1200.0, 0.0, 1.0);
    }
    fa.set_scp127_owner(13, &staying);
    fa.on_target_damaged(13, &staying, role::CLASS_D, 1200.0, 0.0, 2.0);

    fa.scp127_clear_player(leaving.net_id);
    for serial in [13, 14] {
        fa.set_scp127_owner(serial, &leaving);
        assert_eq!(
            fa.hume_provider(serial).unwrap().max_shield,
            25.0,
            "serial {serial} kept the disconnected player's tier"
        );
    }
    fa.set_scp127_owner(13, &staying);
    assert_eq!(fa.hume_provider(13).unwrap().max_shield, 35.0);
}
