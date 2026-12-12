//! SCP-1509 server actions against the extracted prefab: the trigger-gated melee swing,
//! primary/full vs others/half damage selection, the Hume Shield provider, the respawn
//! criteria and the resurrect cooldown / eligibility bookkeeping.

use std::path::Path;

use mirror_proto::NetworkWriter;
use sl_game::firearms::{AddReason, Effect};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::roles::{role, team};
use sl_game::scp1509::{self, msg};
use sl_game::waypoints::RelativePosition;

fn inventories() -> Option<Inventories> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !path.exists() {
        eprintln!("skipped: extracted items.json missing");
        return None;
    }
    let data = ItemData::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    Some(Inventories::new(data))
}

fn attack_cmd() -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u8(msg::ATTACK_PERFORMED);
    RelativePosition::NONE.write(&mut w);
    for c in [0.0f32, 0.0, 0.0, 1.0] {
        w.write_f32(c);
    }
    w.write_u8(0);
    w.into_bytes()
}

#[test]
fn scp1509_swing_needs_a_trigger_and_reports_the_result() {
    let Some(mut inv) = inventories() else {
        return;
    };
    let serial = 41;
    inv.scp1509s.on_added(serial, AddReason::AdminCommand);
    inv.scp1509s.on_equipped(serial, 0.0);
    // AttackPerformed without a trigger: no pending attack.
    inv.scp1509s.on_command(serial, &attack_cmd(), 0.5).unwrap();
    assert!(inv.scp1509s.get(serial).unwrap().pending_attack.is_none());
    // Trigger then perform.
    let out = inv
        .scp1509s
        .on_command(serial, &[msg::ATTACK_TRIGGERED], 1.0)
        .unwrap();
    assert!(out.iter().any(|e| matches!(e, Effect::SerialRpc { payload, .. } if payload.first() == Some(&msg::ATTACK_TRIGGERED))));
    inv.scp1509s.on_command(serial, &attack_cmd(), 1.4).unwrap();
    assert!(inv.scp1509s.get(serial).unwrap().pending_attack.is_some());
    // Finish: a flesh hit sends HitFlesh with the bool.
    let mut out = Vec::new();
    inv.scp1509s.finish_attack(serial, true, false, &mut out);
    assert!(out.iter().any(|e| matches!(e, Effect::SerialRpc { payload, .. } if payload.first() == Some(&msg::ATTACK_PERFORMED_HIT_FLESH) && payload.get(1) == Some(&1))));
    // A miss sends HitMissed.
    let mut out = Vec::new();
    inv.scp1509s.finish_attack(serial, false, false, &mut out);
    assert!(out.iter().any(|e| matches!(e, Effect::SerialRpc { payload, .. } if payload.first() == Some(&msg::ATTACK_PERFORMED_HIT_MISSED))));
    // A wall hit sends HitWall.
    let mut out = Vec::new();
    inv.scp1509s.finish_attack(serial, false, true, &mut out);
    assert!(out.iter().any(|e| matches!(e, Effect::SerialRpc { payload, .. } if payload.first() == Some(&msg::ATTACK_PERFORMED_HIT_WALL))));
}

#[test]
fn scp1509_attack_cooldown_is_tolerant() {
    let Some(mut inv) = inventories() else {
        return;
    };
    let serial = 41;
    inv.scp1509s.on_added(serial, AddReason::AdminCommand);
    inv.scp1509s.on_equipped(serial, 0.0);
    // 0.66 s cooldown (15.0 prefab `_meleeCooldown`), 0.2 s tolerance:
    // ready from 1.0 + 0.66 - 0.2 = 1.46.
    inv.scp1509s
        .on_command(serial, &[msg::ATTACK_TRIGGERED], 1.0)
        .unwrap();
    let out = inv
        .scp1509s
        .on_command(serial, &[msg::ATTACK_TRIGGERED], 1.3)
        .unwrap();
    assert!(out.is_empty(), "too soon even with tolerance");
    let out = inv
        .scp1509s
        .on_command(serial, &[msg::ATTACK_TRIGGERED], 1.5)
        .unwrap();
    assert!(!out.is_empty(), "within the 0.2 s tolerance");
}

#[test]
fn scp1509_hume_provider_while_equipped() {
    let Some(mut inv) = inventories() else {
        return;
    };
    let serial = 41;
    inv.scp1509s.on_added(serial, AddReason::AdminCommand);
    assert!(inv.scp1509s.hume_provider(serial).is_none(), "not equipped");
    inv.scp1509s.on_equipped(serial, 0.0);
    let provider = inv.scp1509s.hume_provider(serial).expect("equipped HS");
    assert_eq!(provider.max_shield, 35.0);
    assert_eq!(provider.regen_rate, 3.0);
    assert_eq!(provider.decay_rate, 10.0);
    assert_eq!(provider.on_damage_pause, 5.0);
    assert_eq!(provider.unequip_decay_delay, 3.0);
    inv.scp1509s.on_holstered(serial);
    assert!(inv.scp1509s.hume_provider(serial).is_none(), "holstered");
}

#[test]
fn scp1509_respawn_criteria_by_killer_faction() {
    // NTF killer -> NtfPrivate; CI killer -> ChaosConscript; Tutorial -> Tutorial.
    assert_eq!(
        scp1509::respawn_role_for(role::NTF_PRIVATE, role::CLASS_D, team::CLASS_D),
        role::NTF_PRIVATE
    );
    assert_eq!(
        scp1509::respawn_role_for(role::CHAOS_MARAUDER, role::SCIENTIST, team::SCIENTISTS),
        role::CHAOS_CONSCRIPT
    );
    assert_eq!(
        scp1509::respawn_role_for(role::TUTORIAL, role::CLASS_D, team::CLASS_D),
        role::TUTORIAL
    );
    // SCP victims (except 049-2 and 939) are skippable.
    assert_eq!(
        scp1509::respawn_role_for(role::NTF_PRIVATE, role::SCP_173, team::SCPS),
        role::NONE
    );
    assert_eq!(
        scp1509::respawn_role_for(role::NTF_PRIVATE, role::SCP_049_2, team::SCPS),
        role::NTF_PRIVATE
    );
    assert_eq!(
        scp1509::respawn_role_for(role::NTF_PRIVATE, role::SCP_939, team::SCPS),
        role::NTF_PRIVATE
    );
    // ClassD killer: back to ClassD while below the start count, else ChaosConscript.
    assert_eq!(
        scp1509::respawn_role_with_counts(
            role::CLASS_D,
            role::SCIENTIST,
            team::SCIENTISTS,
            5,
            5,
            0,
            0,
            2,
            3
        ),
        role::CLASS_D
    );
    assert_eq!(
        scp1509::respawn_role_with_counts(
            role::CLASS_D,
            role::SCIENTIST,
            team::SCIENTISTS,
            5,
            5,
            2,
            0,
            3,
            3
        ),
        role::CHAOS_CONSCRIPT
    );
    // Scientist killer: back to Scientist while below the start count, else FacilityGuard.
    assert_eq!(
        scp1509::respawn_role_with_counts(
            role::SCIENTIST,
            role::CLASS_D,
            team::CLASS_D,
            5,
            5,
            0,
            0,
            3,
            2
        ),
        role::SCIENTIST
    );
    assert_eq!(
        scp1509::respawn_role_with_counts(
            role::SCIENTIST,
            role::CLASS_D,
            team::CLASS_D,
            5,
            5,
            0,
            2,
            3,
            3
        ),
        role::FACILITY_GUARD
    );
}

#[test]
fn scp1509_kill_sets_the_cooldown_and_marks_ineligible() {
    let Some(mut inv) = inventories() else {
        return;
    };
    let serial = 41;
    inv.scp1509s.on_added(serial, AddReason::AdminCommand);
    inv.scp1509s.on_equipped(serial, 0.0);
    let mut out = Vec::new();
    // An NTF kill resolves to NtfPrivate and starts the 30 s cooldown.
    let respawn = inv.scp1509s.on_kill(
        serial,
        role::NTF_PRIVATE,
        role::CLASS_D,
        team::CLASS_D,
        10.0,
        &mut out,
    );
    assert_eq!(respawn, Some(role::NTF_PRIVATE));
    assert!(out.iter().any(|e| matches!(e, Effect::SerialRpc { payload, .. } if payload.first() == Some(&msg::KILLED_PLAYER))));
    assert_eq!(inv.scp1509s.get(serial).unwrap().next_resurrect_time, 40.0);
    // A second kill within the cooldown: KilledPlayer RPC but no respawn.
    let mut out = Vec::new();
    let respawn = inv.scp1509s.on_kill(
        serial,
        role::NTF_PRIVATE,
        role::CLASS_D,
        team::CLASS_D,
        20.0,
        &mut out,
    );
    assert_eq!(respawn, None);
    assert!(!out.is_empty());
}

#[test]
fn scp1509_spectator_selection_prefers_faction_and_marks_ineligible() {
    let Some(mut inv) = inventories() else {
        return;
    };
    let serial = 41;
    inv.scp1509s.on_added(serial, AddReason::AdminCommand);
    // Two spectators: conn 2 spectating longer, conn 3 with a matching previous role.
    inv.scp1509s.record_role(2, role::SCIENTIST);
    inv.scp1509s.record_role(3, role::NTF_PRIVATE);
    let candidates = [(2, 100.0), (3, 10.0)];
    // Respawn as NtfPrivate: conn 3's previous role matches the team, preferred over conn 2.
    let chosen =
        inv.scp1509s
            .pick_spectator(role::NTF_PRIVATE, team::FOUNDATION_FORCES, &candidates);
    assert_eq!(chosen, Some(3));
    assert!(
        !inv.scp1509s.is_eligible(3),
        "the resurrected player is ineligible"
    );
    assert!(inv.scp1509s.is_eligible(2));
    // Next pick takes conn 2 (the only eligible one left).
    let chosen =
        inv.scp1509s
            .pick_spectator(role::NTF_PRIVATE, team::FOUNDATION_FORCES, &candidates);
    assert_eq!(chosen, Some(2));
    // A victim marked ineligible cannot be picked.
    inv.scp1509s.mark_ineligible(5);
    assert!(!inv.scp1509s.is_eligible(5));
}

#[test]
fn scp1509_can_resurrect_status_syncs() {
    let Some(mut inv) = inventories() else {
        return;
    };
    let serial = 41;
    inv.scp1509s.on_added(serial, AddReason::AdminCommand);
    let mut out = Vec::new();
    inv.scp1509s.set_can_resurrect(serial, true, &mut out);
    assert!(out.iter().any(|e| matches!(e, Effect::SerialRpc { payload, .. } if payload.first() == Some(&msg::CAN_RESURRECT))));
    assert!(inv.scp1509s.get(serial).unwrap().can_resurrect);
    // No change: no RPC.
    let mut out = Vec::new();
    inv.scp1509s.set_can_resurrect(serial, true, &mut out);
    assert!(out.is_empty());
    let mut out = Vec::new();
    inv.scp1509s.set_can_resurrect(serial, false, &mut out);
    assert!(out.iter().any(|e| matches!(e, Effect::SerialRpc { payload, .. } if payload.first() == Some(&msg::CAN_NOT_RESURRECT))));
    // The late-join snapshot carries the status.
    let sync = inv.scp1509s.new_player_sync();
    assert!(sync.iter().any(|(_, t, p)| *t == item::SCP1509 && p.first() == Some(&msg::NEW_PLAYER_FULL_RESYNC)));
}
