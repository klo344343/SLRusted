//! `PlayerStats`: the synced stat modules and what a role change sets them to
//! (`StatBase.ClassChanged`), sent as `StatMessage`s on the next update.

use mirror_proto::NetworkWriter;

use crate::roles::PlayerRole;

pub const STAT_MESSAGE: &str = "PlayerStatsSystem.SyncedStatMessages+StatMessage";

/// `SyncedStatBase.SyncMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    Private,
    PrivateAndSpectators,
    Public,
}

/// A synced stat's values after a role change, encoded as its `WriteValue` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatValues {
    /// `SyncId`: the index among the synced modules of `PlayerStats.DefinedModules`.
    pub sync_id: u8,
    pub mode: SyncMode,
    pub current: Vec<u8>,
    pub max: Vec<u8>,
}

/// `Mathf.CeilToInt` clamped to a ushort, as the health-like stats write.
fn ushort(v: f32) -> Vec<u8> {
    (v.ceil().clamp(0.0, 65535.0) as u16).to_le_bytes().to_vec()
}

/// The modules in `PlayerStats.DefinedModules` order after `ClassChanged` for a role with
/// `health` (`IHealthbarRole.MaxHealth`, 0 without a health bar) and, for hume shielded roles,
/// its full shield: Health, Ahp, Stamina, AdminFlags, HumeShield, Vigor, Essence.
pub fn class_changed(health: f32, hume_shield: Option<f32>, admin_flags: u8) -> Vec<StatValues> {
    vec![
        // HealthStat: max and current set to the role's MaxHealth.
        StatValues {
            sync_id: 0,
            mode: SyncMode::PrivateAndSpectators,
            current: ushort(health),
            max: ushort(health),
        },
        // AhpStat: max so far reset to 75, nothing active.
        StatValues {
            sync_id: 1,
            mode: SyncMode::PrivateAndSpectators,
            current: ushort(0.0),
            max: ushort(75.0),
        },
        // StaminaStat: full (byte RoundToInt(v * 255)).
        StatValues {
            sync_id: 2,
            mode: SyncMode::PrivateAndSpectators,
            current: vec![255],
            max: vec![255],
        },
        // AdminFlagsStat: flags, max (0).
        StatValues {
            sync_id: 3,
            mode: SyncMode::Public,
            current: vec![admin_flags],
            max: vec![0],
        },
        // HumeShieldStat: without a hume shield the max is float.MinValue; with one, the shield
        // starts full (DynamicHumeShieldController.SpawnObject) and the max follows HsMax. The
        // max is written as a float. `float.MinValue` is only for roles that are not
        // `IHumeShieldedRole`: the client treats it as "no override" and recomputes the max from
        // its own prefab, so a shielded role must send its real HsMax here.
        StatValues {
            sync_id: 4,
            mode: SyncMode::PrivateAndSpectators,
            current: ushort(hume_shield.unwrap_or(0.0)),
            max: hume_shield.unwrap_or(f32::MIN).to_le_bytes().to_vec(),
        },
        // VigorStat: max 1, current 0 (byte CeilToInt(v * 255)).
        StatValues {
            sync_id: 5,
            mode: SyncMode::PrivateAndSpectators,
            current: vec![0],
            max: vec![255],
        },
        // EssenceStat (15.0 `DefinedModules` appends it): `ClassChanged` sets
        // max 100, current 0 for every role.
        essence_stat(0.0, 100.0),
    ]
}

/// `HumeShieldStat.ClassChanged`: the `float.MinValue` sentinel is written only for roles that are
/// not `IHumeShieldedRole`. A role with a hume shield controller must always report a real max, so
/// a shielded role whose curve could not be evaluated reports 0 instead of the sentinel.
pub fn hume_shield_max(shielded: bool, computed: Option<f32>) -> Option<f32> {
    if shielded {
        Some(computed.unwrap_or(0.0))
    } else {
        None
    }
}

/// `Scp939BreathController.SpawnObject` calls `StaminaStat.ChangeSyncMode(Public)`
/// on the server, so remote clients can drive the 939 breath loops from its
/// exhaustion; every other role keeps the default private-and-spectators mode.
pub fn stamina_mode_for_role(role: i8) -> SyncMode {
    if role == crate::roles::role::SCP_939 {
        SyncMode::Public
    } else {
        SyncMode::PrivateAndSpectators
    }
}

/// `SyncedStatBase.CanReceive` for a remote receiver.
pub fn can_receive(mode: SyncMode, receiver_is_owner: bool, receiver: &PlayerRole) -> bool {
    match mode {
        SyncMode::Private => receiver_is_owner,
        SyncMode::PrivateAndSpectators => receiver_is_owner || !receiver.is_alive(),
        SyncMode::Public => true,
    }
}

/// `EssenceStat` (SCP-953) sync values: both written as `ushort` floors
/// (`EssenceStat.WriteValue`), max 100 from `ClassChanged`.
pub fn essence_stat(cur: f32, max: f32) -> StatValues {
    let encode = |v: f32| {
        (v.floor().clamp(0.0, 65535.0) as u16)
            .to_le_bytes()
            .to_vec()
    };
    StatValues {
        sync_id: 6,
        mode: SyncMode::PrivateAndSpectators,
        current: encode(cur),
        max: encode(max),
    }
}

/// `SyncedStatMessages.Serialize`: net id, sync id, type (0 current, 1 max), value.
pub fn write_stat(w: &mut NetworkWriter, net_id: u32, stat: &StatValues, max: bool) {
    w.write_u32(net_id)
        .write_u8(stat.sync_id)
        .write_u8(max as u8)
        .write_bytes(if max { &stat.max } else { &stat.current });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::role;

    #[test]
    fn hume_shield_max_never_sends_the_sentinel_to_a_shielded_role() {
        // `HumeShieldStat.ClassChanged`: float.MinValue only for roles without
        // `IHumeShieldedRole`. This is the forced-role SCP-939 report: a shielded role whose
        // curve was not evaluated (the old raw-m_Curve roles.json) must report 0, not the
        // sentinel.
        assert_eq!(hume_shield_max(false, None), None);
        assert_eq!(hume_shield_max(true, None), Some(0.0));
        assert_eq!(hume_shield_max(true, Some(350.0)), Some(350.0));
        // The sentinel path itself still exists for unshielded roles, exactly as the original.
        let stats = class_changed(100.0, hume_shield_max(false, None), 0);
        assert_eq!(stats[4].max, f32::MIN.to_le_bytes().to_vec());
        // A shielded role never encodes it.
        let stats = class_changed(2500.0, hume_shield_max(true, None), 0);
        assert_eq!(stats[4].max, 0.0f32.to_le_bytes().to_vec());
        assert_ne!(stats[4].max, f32::MIN.to_le_bytes().to_vec());
    }

    #[test]
    fn scp939_stamina_syncs_publicly() {
        // `Scp939BreathController.SpawnObject` (server): the 939's stamina is
        // public, so an alive non-owner receiver may receive it.
        assert_eq!(stamina_mode_for_role(role::SCP_939), SyncMode::Public);
        assert_eq!(
            stamina_mode_for_role(role::CLASS_D),
            SyncMode::PrivateAndSpectators
        );
        assert!(can_receive(
            stamina_mode_for_role(role::SCP_939),
            false,
            &alive()
        ));
        assert!(!can_receive(
            stamina_mode_for_role(role::CLASS_D),
            false,
            &alive()
        ));
    }

    #[test]
    fn class_d_health() {
        let stats = class_changed(100.0, None, 0);
        let mut w = NetworkWriter::new();
        write_stat(&mut w, 7, &stats[0], false);
        assert_eq!(w.as_bytes(), &[7, 0, 0, 0, 0, 0, 100, 0]);
        assert!(can_receive(
            SyncMode::PrivateAndSpectators,
            true,
            &PlayerRole::default()
        ));
        let alive = PlayerRole {
            role: role::CLASS_D,
            ..Default::default()
        };
        assert!(!can_receive(SyncMode::PrivateAndSpectators, false, &alive));
    }

    #[test]
    fn every_dead_receiver_can_get_private_and_spectator_stats() {
        let mode = SyncMode::PrivateAndSpectators;
        assert!(can_receive(mode, true, &alive()));
        assert!(can_receive(mode, false, &dead(role::SPECTATOR)));
        assert!(can_receive(mode, false, &dead(role::OVERWATCH)));
        assert!(!can_receive(mode, false, &alive()));
        assert!(!can_receive(
            SyncMode::Private,
            false,
            &dead(role::SPECTATOR)
        ));
        assert!(can_receive(SyncMode::Public, false, &alive()));
    }

    fn alive() -> PlayerRole {
        PlayerRole {
            role: role::CLASS_D,
            ..Default::default()
        }
    }

    fn dead(role_id: i8) -> PlayerRole {
        PlayerRole {
            role: role_id,
            ..Default::default()
        }
    }
}
