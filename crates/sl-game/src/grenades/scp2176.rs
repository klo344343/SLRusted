//! SCP-2176 Ghostlight projectile config and shatter state (`Scp2176Projectile`).
//!
//! An inventory throw starts the fuse immediately. Its collision handler restarts the fuse
//! through `ServerActivate` whenever the incoming speed
//! squared reaches `6.5²`, plays the drop sound once, and shatters at once past `8.5²`. The
//! shatter is handled by the session: room light flicker, `HczTesla` overload and the
//! `Lockdown2176` door pass.

use mirror_proto::{RemoteCall, function_hash};
use sl_net::server::RELIABLE;
use sl_net::{MirrorServer, world::World};
use sl_physics::Hit;
use sl_proto::{ObjectTemplate, Schema};

use crate::geometry::{Vec3, dot};

use super::RawProjectile;

pub const RPC_MAKE_SOUND: &str =
    "System.Void InventorySystem.Items.ThrowableProjectiles.Scp2176Projectile::RpcMakeSound()";

/// `Scp2176Projectile.ActivateVelocity` squared.
const ACTIVATE_VELOCITY_SQR: f32 = 42.25;
/// `Scp2176Projectile.ShatterVelocity` squared.
const SHATTER_VELOCITY_SQR: f32 = 72.25;

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub(crate) lockdown_duration: f32,
}

impl Config {
    pub(crate) fn resolve(raw: &RawProjectile) -> Option<Self> {
        let value = raw.fields.get("LockdownDuration")?.as_f64()? as f32;
        value.is_finite().then_some(Self {
            lockdown_duration: value,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectileState {
    pub(crate) activated: bool,
    pub(crate) played_drop_sound: bool,
    /// `_hasTriggered` was reached by a `ServerFuseEnd` in this step.
    pub(crate) shatter_now: bool,
    sound_sent: bool,
}

/// `Scp2176Projectile.ProcessCollision`. `incoming` is the velocity just before the generic
/// integrator damped it; `fuse` is `TimeGrenade._fuseTime`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_bounce(
    _cfg: &Config,
    state: &mut ProjectileState,
    incoming: Vec3,
    fuse: f64,
    _position: &mut Vec3,
    _velocity: &mut Vec3,
    end: &mut f64,
    _resting: &mut bool,
    _hit: &Hit,
    sim_time: f64,
) -> bool {
    let impact = dot(incoming, incoming);
    if state.shatter_now || impact < ACTIVATE_VELOCITY_SQR {
        return false;
    }
    // `ServerActivate` restarts the ten second fuse on every hard enough collision until the
    // projectile finally shatters.
    state.activated = true;
    *end = sim_time + fuse;
    if impact >= SHATTER_VELOCITY_SQR {
        state.shatter_now = true;
        return true;
    }
    state.played_drop_sound = true;
    false
}

/// Replicates the `_playedDropSound` SyncVar and RPC for an already locked thrown Ghostlight.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_after_step(
    _cfg: &Config,
    state: &mut ProjectileState,
    net_id: u32,
    component: u8,
    template: &ObjectTemplate,
    schema: &Schema,
    world: &mut World,
    server: &mut MirrorServer,
    now: f64,
) {
    let Some(behaviour) = template.behaviours.get(component as usize) else {
        return;
    };
    if state.played_drop_sound && !state.sound_sent {
        state.sound_sent = true;
        if let Some(object) = world.get_mut(net_id) {
            let _ = crate::objects::set_sync_var(
                schema,
                template,
                object,
                &behaviour.script,
                "_playedDropSound",
                serde_json::json!(true),
            );
        }
        world.send_rpc(
            server,
            RemoteCall {
                net_id,
                component_index: component,
                function_hash: function_hash(RPC_MAKE_SOUND),
                payload: Vec::new(),
            },
            true,
            RELIABLE,
            now,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;
    use sl_physics::Hit;

    use super::*;

    fn cfg() -> Config {
        Config {
            lockdown_duration: 13.0,
        }
    }

    fn raw() -> RawProjectile {
        RawProjectile {
            asset_id: 1,
            fields: json!({"LockdownDuration": 13.0}),
            curves: HashMap::new(),
            radius: 0.0187,
            bounciness: 0.6,
            dynamic_friction: 0.5,
            linear_damping: 0.0,
            angular_damping: 0.0,
            layer: None,
            root_layer: None,
        }
    }

    fn hit() -> Hit {
        Hit {
            distance: 0.0,
            point: [0.0; 3],
            normal: [0.0, 1.0, 0.0],
            layer: 0,
            group: 0,
            owner: 0,
            instance: 0,
        }
    }

    fn collide(state: &mut ProjectileState, incoming: Vec3, time: f64) -> (bool, f64, bool) {
        let mut position = [0.0; 3];
        let mut velocity = [0.0; 3];
        let mut end = f64::INFINITY;
        let mut resting = false;
        let exploded = on_bounce(
            &cfg(),
            state,
            incoming,
            10.0,
            &mut position,
            &mut velocity,
            &mut end,
            &mut resting,
            &hit(),
            time,
        );
        (exploded, end, state.shatter_now)
    }

    #[test]
    fn resolve_reads_the_lockdown_duration() {
        assert_eq!(Config::resolve(&raw()).unwrap().lockdown_duration, 13.0);
    }

    #[test]
    fn impacts_below_the_threshold_leave_the_fuse_alone() {
        let mut state = ProjectileState::default();
        let (exploded, end, _) = collide(&mut state, [0.0, -6.0, 0.0], 1.0);
        assert!(!exploded);
        assert!(!state.activated);
        assert_eq!(end, f64::INFINITY);

        let (exploded, end, _) = collide(&mut state, [0.0, -7.0, 0.0], 2.0);
        assert!(!exploded);
        assert!(state.activated);
        assert!(state.played_drop_sound);
        assert_eq!(end, 12.0, "ServerActivate: TargetTime = now + fuse");
    }

    #[test]
    fn every_hard_collision_restarts_the_fuse() {
        let mut state = ProjectileState::default();
        collide(&mut state, [0.0, -7.0, 0.0], 2.0);
        let (_, end, _) = collide(&mut state, [0.0, -8.0, 0.0], 5.0);
        assert_eq!(end, 15.0);
    }

    #[test]
    fn a_fast_impact_shatters_immediately() {
        let mut state = ProjectileState::default();
        let (exploded, end, shatter) = collide(&mut state, [0.0, -9.0, 0.0], 3.0);
        assert!(exploded);
        assert!(shatter);
        assert!(state.activated);
        assert_eq!(end, 13.0);
        assert!(
            !state.played_drop_sound,
            "a shattering hit does not play the drop"
        );
    }
}
