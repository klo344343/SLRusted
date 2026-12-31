//! Who is sent whose position: `FpcServerPositionDistributor.WriteAll` with the
//! `VisibilityController` of both roles.

use std::collections::HashSet;

use sl_net::ConnectionId;

use super::Session;
use crate::effects::Effect;
use crate::fpc::FpcState;
use crate::geometry::{Vec3, sqr_distance};
use crate::roles::{is_fpc, role};
use crate::scp096::rage_state;
use crate::voice::{VISIBILITY_RANGE_SQR, VISIBILITY_SURFACE_RANGE_SQR, invisibility};

/// `Scp096VisibilityController.RageRangeBuffer`.
const RAGE_RANGE_BUFFER: f32 = 10.0;

/// A player as everyone else's controllers see them.
struct Seen {
    conn: ConnectionId,
    /// None without a first person role: such a player has no range.
    body: Option<Body>,
}

struct Body {
    role: i8,
    team: i32,
    position: Vec3,
    /// `InvisibilityFlags` that do not depend on the observer.
    flags: u32,
    /// `NormalMaxRangeSqr` and `SurfaceMaxRangeSqr`.
    ranges: (f32, f32),
}

fn is_scp1507(id: i8) -> bool {
    matches!(
        id,
        role::FLAMINGO | role::ALPHA_FLAMINGO | role::ZOMBIE_FLAMINGO
    )
}

impl Session {
    /// Fills a row for every receiver: which of `targets` it must not know the position of.
    /// Receivers without a first person role, such as spectators and SCP-079, get everyone.
    /// `submerged` are the pairs of [`Session::scp106_hidden_pairs`].
    pub(super) fn hidden_targets(
        &self,
        receivers: &[(ConnectionId, String)],
        targets: &[(ConnectionId, i32, FpcState)],
        submerged: &HashSet<(ConnectionId, ConnectionId)>,
        out: &mut Vec<bool>,
    ) {
        out.clear();
        out.reserve(receivers.len() * targets.len());
        let seen: Vec<Seen> = targets.iter().map(|(conn, ..)| self.seen(*conn)).collect();
        for (receiver, _) in receivers {
            let observer = self.seen(*receiver).body;
            // Costs a raycast in places without a room, so only when somebody is far away.
            let mut on_surface = None;
            for target in &seen {
                let hidden = submerged.contains(&(*receiver, target.conn))
                    || match (&observer, &target.body) {
                        (Some(observer), Some(body)) if *receiver != target.conn => !self
                            .validates(*receiver, observer, target.conn, body, || {
                                *on_surface.get_or_insert_with(|| {
                                    self.rooms.zone_at(observer.position, self.physics.as_ref())
                                        == crate::zones::zone::SURFACE
                                })
                            }),
                        _ => false,
                    };
                out.push(hidden);
            }
        }
    }

    fn seen(&self, conn: ConnectionId) -> Seen {
        let state = self
            .roles
            .get(&conn)
            .filter(|state| state.is_alive() && is_fpc(state.role) && self.fpc.contains_key(&conn));
        Seen {
            conn,
            body: state.map(|state| Body {
                role: state.role,
                team: self.team_of(conn),
                position: state.position,
                flags: if self
                    .effects
                    .active(conn, Effect::Invisible, self.simulation_now)
                {
                    invisibility::SCP268
                } else {
                    invisibility::NONE
                },
                ranges: self.visibility_ranges(conn, state.role),
            }),
        }
    }

    /// `FpcVisibilityController.NormalMaxRangeSqr` and `SurfaceMaxRangeSqr` of a role.
    fn visibility_ranges(&self, conn: ConnectionId, id: i8) -> (f32, f32) {
        let (normal, surface) = (VISIBILITY_RANGE_SQR, VISIBILITY_SURFACE_RANGE_SQR);
        if is_scp1507(id) {
            return (surface, surface);
        }
        // `Scp096VisibilityController.EnsureVisiblityForState`: as far as it can be heard.
        let heard = (id == role::SCP_096)
            .then(|| {
                let rage = self.scp096.get(&conn)?.rage;
                let params = self.scp096_params.as_ref()?;
                let distance = *params.audio_distances.get(usize::from(rage))?;
                Some((distance + RAGE_RANGE_BUFFER).powi(2).round_ties_even())
            })
            .flatten()
            .unwrap_or(0.0);
        (normal.max(heard), surface.max(heard))
    }

    /// `VisibilityController.ValidateVisibility(target)` of the observer's role. The senses of
    /// SCP-939 are left to its client, which hides whoever it does not sense by itself.
    fn validates(
        &self,
        receiver: ConnectionId,
        observer: &Body,
        target: ConnectionId,
        body: &Body,
        on_surface: impl FnOnce() -> bool,
    ) -> bool {
        // `Scp1507VisibilityController` and `ZombieVisibilityController`.
        if (is_scp1507(observer.role) && is_scp1507(body.role) && observer.team == body.team)
            || (observer.role == role::SCP_049_2 && body.role == role::SCP_049)
        {
            return true;
        }
        let mut ignored = invisibility::NONE;
        if self
            .effects
            .active(receiver, Effect::Scp1344, self.simulation_now)
        {
            ignored |= invisibility::SCP1344_BYPASS;
        }
        // `Scp096VisibilityController.HideNonTargets`.
        if observer.role == role::SCP_096
            && let Some(scp) = self.scp096.get(&receiver)
            && matches!(scp.rage, rage_state::DISTRESSED | rage_state::ENRAGED)
        {
            if !scp.targets.contains(&target) {
                return false;
            }
            ignored |= invisibility::OUT_OF_RANGE | invisibility::SCP268;
        }
        if body.flags & !ignored != 0 {
            return false;
        }
        if ignored & invisibility::OUT_OF_RANGE != 0 {
            return true;
        }
        // `FpcVisibilityController.IsInRange`.
        let (normal, surface) = body.ranges;
        let distance = sqr_distance(body.position, observer.position);
        let height = body.position[1] - observer.position[1];
        distance < normal
            || (distance < surface && height * height < normal && on_surface())
            || self.sees_outline(target, observer.role, observer.team)
    }
}

#[cfg(test)]
mod tests {
    use super::super::view_yaw_tests::test_session;
    use super::*;
    use crate::roles::PlayerRole;

    /// A session with 1 at the origin and 2 at `position`.
    fn pair(first: i8, second: i8, position: Vec3) -> Session {
        let mut session = test_session();
        for (conn, id, position) in [(1, first, [0.0; 3]), (2, second, position)] {
            session.order.push(conn);
            let state = PlayerRole {
                role: id,
                position,
                ..Default::default()
            };
            session.roles.insert(conn, state);
            session.fpc.insert(conn, FpcState::default());
        }
        session
    }

    /// Whether 1 is told where 2 is.
    fn sees(session: &Session, on_surface: bool) -> bool {
        let [observer, target] = [1, 2].map(|conn| session.seen(conn).body.unwrap());
        session.validates(1, &observer, 2, &target, || on_surface)
    }

    #[test]
    fn a_human_is_seen_within_the_range_of_the_zone() {
        let at = |position| pair(role::CLASS_D, role::SCIENTIST, position);
        assert!(sees(&at([36.0, 0.0, 0.0]), false));
        assert!(!sees(&at([37.0, 0.0, 0.0]), false));
        assert!(sees(&at([99.0, 0.0, 0.0]), true));
        assert!(!sees(&at([101.0, 0.0, 0.0]), true));
        // Another level is never near enough, not even below the surface.
        assert!(!sees(&at([0.0, 200.0, 0.0]), false));
        assert!(!sees(&at([0.0, 37.0, 0.0]), true));
    }

    #[test]
    fn the_hat_hides_from_everyone_without_the_visor() {
        let mut session = pair(role::CLASS_D, role::SCIENTIST, [2.0, 0.0, 0.0]);
        session.effects.activate_for_test(2, Effect::Invisible);
        assert!(!sees(&session, false));
        session.effects.activate_for_test(1, Effect::Scp1344);
        assert!(sees(&session, false));
        session.roles.get_mut(&2).unwrap().position = [90.0, 0.0, 0.0];
        assert!(sees(&session, false), "the visor has no range");
    }

    #[test]
    fn scps_keep_their_own_rules() {
        let far = [100.0, 0.0, 0.0];
        assert!(sees(&pair(role::SCP_049_2, role::SCP_049, far), false));
        assert!(!sees(&pair(role::SCP_049, role::CLASS_D, far), false));
        assert!(sees(
            &pair(role::FLAMINGO, role::ALPHA_FLAMINGO, far),
            false
        ));
        // The flamingos are seen as far inside as outside.
        let near = [90.0, 0.0, 0.0];
        assert!(sees(&pair(role::CLASS_D, role::FLAMINGO, near), false));

        let mut session = pair(role::SCP_096, role::CLASS_D, far);
        let mut scp = crate::scp096::Scp096::spawn();
        assert!(!sees(&session, false));
        scp.rage = rage_state::ENRAGED;
        session.scp096.insert(1, scp);
        assert!(!sees(&session, false), "not a target");
        session.scp096.get_mut(&1).unwrap().targets.insert(2);
        assert!(sees(&session, false), "a target, however far");
    }

    #[test]
    fn an_enraged_scp096_is_seen_as_far_as_it_is_heard() {
        let mut session = pair(role::CLASS_D, role::SCP_096, [150.0, 0.0, 0.0]);
        let (params, enraged) = crate::scp096::test_pry_gate_actor();
        session.scp096_params = Some(params);
        session.scp096.insert(2, crate::scp096::Scp096::spawn());
        assert!(!sees(&session, false));
        session.scp096.insert(2, enraged);
        assert!(sees(&session, false));
    }

    #[test]
    fn whoever_only_watches_gets_everyone() {
        let mut session = pair(role::CLASS_D, role::SCIENTIST, [500.0, 0.0, 0.0]);
        session.effects.activate_for_test(2, Effect::Invisible);
        let targets = [1, 2].map(|conn| (conn, conn, FpcState::default()));
        let row = |session: &Session, submerged: &HashSet<_>| {
            let mut out = Vec::new();
            session.hidden_targets(&[(1, String::new())], &targets, submerged, &mut out);
            out
        };
        assert_eq!(row(&session, &HashSet::new()), [false, true]);
        for id in [role::SPECTATOR, role::OVERWATCH, role::SCP_079] {
            session.roles.get_mut(&1).unwrap().role = id;
            session.fpc.remove(&1);
            assert_eq!(row(&session, &HashSet::new()), [false, false], "{id}");
        }
        assert_eq!(row(&session, &HashSet::from([(1, 2)])), [false, true]);
    }
}
