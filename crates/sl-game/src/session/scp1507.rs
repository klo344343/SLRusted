//! `Session` integration for SCP-1507: the flamingo roles' subroutine dispatch, the swarm
//! update and regeneration, the peck damage and door attacks, the vocalize concussion and
//! ragdoll revival, and the tape-triggered spawner (`Scp1507Spawner`).

use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::damage::Outcome;
use crate::effects::Effect as Status;
use crate::geometry::Vec3;
use crate::players::Players;
use crate::roles::{change_reason, is_flamingo, role};
use crate::scp1507::{Action, Me, Scp1507, Scp1507Params};

/// `Scp1507Spawner` constants.
const SPAWN_WAVE_SET_TIME: f64 = 240.0;
const MINIWAVE_TIMER_MULTIPLIER: f64 = 0.5;
const SPAWN_ANIM_DELAY: f64 = 5.0;
const MIN_SPECTATORS_PERCENT: f32 = 0.3;
const MIN_SPAWN_DELAY: f64 = 7.0;
const MAX_SPAWN_DELAY: f64 = 180.0;
/// `Scp1507Spawner.PostDetonationSpawnpoint`.
const POST_DETONATION_SPAWNPOINT: Vec3 = [124.0, 288.85, 27.0];
/// `Scp1507Spawner.State`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnerState {
    Idle,
    WaitForRespawnCycle,
    WaitForSpectators,
    Spawning,
    Spawned,
}

/// The tape-triggered flamingo spawner (`Scp1507Spawner`, static in the game).
#[derive(Clone, Debug)]
pub struct FlamingoSpawner {
    pub state: SpawnerState,
    alpha: Option<ConnectionId>,
    elapsed: f64,
}

impl Default for FlamingoSpawner {
    fn default() -> Self {
        Self {
            state: SpawnerState::Idle,
            alpha: None,
            elapsed: 0.0,
        }
    }
}

impl Session {
    /// Enables SCP-1507's abilities.
    pub fn set_scp1507(&mut self, params: Scp1507Params) {
        self.scp1507_params = Some(params);
    }

    /// `Scp1507MovementModule`: the walk speed plus the swarm boost.
    pub(crate) fn scp1507_speed_boost(&self, conn: ConnectionId) -> f32 {
        self.scp1507.get(&conn).map_or(0.0, Scp1507::speed_boost)
    }

    /// Whether the tape-triggered flamingo spawner is running (tests).
    pub fn flamingo_spawner_active(&self) -> bool {
        !matches!(
            self.flamingo_spawner.state,
            SpawnerState::Idle | SpawnerState::Spawned
        )
    }

    /// Override the active holiday (tests).
    pub fn set_active_holiday(&mut self, holiday: i32) {
        self.config.active_holiday = holiday;
    }

    /// Whether a player has a status effect active (tests).
    pub fn has_effect(&self, conn: ConnectionId, name: &str) -> bool {
        crate::effects::by_name(name)
            .is_some_and(|e| self.effects.active(conn, e, self.simulation_now))
    }

    fn scp1507_me(&self, conn: ConnectionId, players: &Players) -> Option<Me> {
        let state = self.roles.get(&conn).copied()?;
        let handle = players.get(conn)?;
        Some(Me {
            conn,
            player_id: handle.player_id,
            net_id: handle.net_id,
            nickname: self.nicknames.get(&conn).cloned().unwrap_or_default(),
            role: state.role,
            team: self.team_of(conn),
            position: state.position,
            camera: self.camera(conn, &state),
        })
    }

    /// A `SubroutineMessage` from a SCP-1507.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_scp1507_subroutine(
        &mut self,
        conn: ConnectionId,
        index: u8,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, mirror_proto::ReadError> {
        let Some(p) = self.scp1507_params.clone() else {
            return Ok(Vec::new());
        };
        let Some(mut state) = self.scp1507.remove(&conn) else {
            return Ok(Vec::new());
        };
        let Some(me) = self.scp1507_me(conn, players) else {
            self.scp1507.insert(conn, state);
            return Ok(Vec::new());
        };
        let viewers = self.viewers(conn, players, now);
        let actions = state.on_command(&p, &self.context(now), index, payload, &me, &viewers);
        self.scp1507.insert(conn, state);
        let mut logs = Vec::new();
        for action in actions? {
            logs.extend(self.run_scp1507_action(conn, action, players, world, server, now));
        }
        Ok(logs)
    }

    /// Every SCP-1507's frame update (the swarm).
    pub(super) fn update_scp1507(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let Some(p) = self.scp1507_params.clone() else {
            return Vec::new();
        };
        // All flamingos with their team and position, for the flock computation.
        let flamingos: Vec<(ConnectionId, i32, Vec3)> = self
            .roles
            .iter()
            .filter(|(_, r)| is_flamingo(r.role) && r.is_alive())
            .map(|(&c, r)| (c, self.team_of(c), r.position))
            .collect();
        let mut logs = Vec::new();
        let owners: Vec<ConnectionId> = self.scp1507.keys().copied().collect();
        for conn in owners {
            let Some(mut state) = self.scp1507.remove(&conn) else {
                continue;
            };
            let Some(me) = self.scp1507_me(conn, players) else {
                continue;
            };
            let (actions, heal) = state.update(&p, &me, &flamingos, dt);
            self.scp1507.insert(conn, state);
            if heal > 0.0 {
                let gain = self.health.get_mut(&conn).map(|health| {
                    let before = health.health;
                    health.health = (health.health + heal).min(health.max_health);
                    (before, health.health)
                });
                if let Some((before, after)) = gain {
                    self.send_health(conn, players, server, now);
                    self.dispatch_player_healed(conn, before, after, players, server);
                }
            }
            for action in actions {
                logs.extend(self.run_scp1507_action(conn, action, players, world, server, now));
            }
        }
        logs
    }

    #[allow(clippy::too_many_arguments)]
    fn run_scp1507_action(
        &mut self,
        owner: ConnectionId,
        action: Action,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let Some(p) = self.scp1507_params.clone() else {
            return Vec::new();
        };
        match action {
            Action::Rpc { index, payload, to } => {
                self.send_subroutine(owner, index, payload, &to, players, server, now);
                Vec::new()
            }
            Action::Damage { victim, handler } => {
                let (outcome, _, accepted) = self.deal_damage_with_acceptance(
                    victim,
                    handler,
                    Some(owner),
                    players,
                    world,
                    server,
                    now,
                );
                // PB2 DamagePlayer initially sets MissedPlayer and only clears
                // it when PlayerStats.DealDamage returns true. A selected but
                // protected target is not an empty swing: no miss audio.
                let flags = if !accepted {
                    crate::scp1507::PECK_MISSED_PLAYER
                } else if outcome == Outcome::Death {
                    crate::scp3114::attack_result::KILLED_PLAYER
                } else {
                    crate::scp3114::attack_result::ATTACKED_PLAYER
                };
                if let Some(mut state) = self.scp1507.remove(&owner) {
                    let out = state.finish_attack(&p, flags, false, false);
                    self.scp1507.insert(owner, state);
                    for action in out {
                        self.run_scp1507_action(owner, action, players, world, server, now);
                    }
                }
                if outcome == Outcome::Death {
                    vec![format!(
                        "connection {victim} was pecked to death by SCP-1507 (connection {owner})"
                    )]
                } else {
                    Vec::new()
                }
            }
            Action::DoorAttack { groups } => {
                let mut attacked = false;
                for group in groups {
                    if self.door_targets.contains_key(&group) {
                        self.pending_door_ops
                            .push(crate::doors::DoorOp::DamageByNetId {
                                net_id: group,
                                damage: Scp1507::door_damage(),
                                damage_type: crate::doors::damage_type::SCP096,
                            });
                        attacked = true;
                    }
                }
                if let Some(mut state) = self.scp1507.remove(&owner) {
                    let out = state.finish_attack(&p, 0, attacked, !attacked);
                    self.scp1507.insert(owner, state);
                    for action in out {
                        self.run_scp1507_action(owner, action, players, world, server, now);
                    }
                }
                Vec::new()
            }
            Action::Concuss { victims } => {
                for victim in victims {
                    self.effects.extend_state(
                        victim,
                        Status::Concussed,
                        1,
                        Scp1507::concussion_duration(),
                        self.simulation_now,
                        players,
                        world,
                    );
                }
                Vec::new()
            }
            Action::ReviveProgress { vocalizer } => {
                self.scp1507_revive_progress(vocalizer, players, world, server, now);
                Vec::new()
            }
        }
    }

    /// `Scp1507Ragdoll.OnVocalize`: nearby flamingo ragdolls of the same team gain revival
    /// progress; at 1 the owner respawns as the ragdoll's role (half health, Revived).
    fn scp1507_revive_progress(
        &mut self,
        vocalizer: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(vstate) = self.roles.get(&vocalizer).copied() else {
            return;
        };
        if !is_flamingo(vstate.role) {
            return;
        }
        let team = self.team_of(vocalizer);
        let is_alpha = vstate.role == role::ALPHA_FLAMINGO;
        let mut ragdolls: Vec<_> = self
            .ragdoll_records
            .values()
            .filter_map(|record| {
                let owner = record.owner?;
                (is_flamingo(record.role)
                    && self.spawnpoints.team(i32::from(record.role)) == Some(team))
                .then_some((record.net_id, owner, record.owner_player_id, record.role))
            })
            .collect();
        ragdolls.sort_unstable_by_key(|entry| entry.0);
        for (net_id, owner, player_id, role_id) in ragdolls {
            // SpectatorRole.ReadyToRespawn excludes dedicated/unverified owners.
            // A dummy has no transport readiness bit, but can participate.
            if owner == HOST_CONNECTION
                || !(players.is_dummy(owner) || server.is_ready(owner))
                || players.get(owner).is_none_or(|h| h.player_id != player_id)
                || self
                    .roles
                    .get(&owner)
                    .is_none_or(|r| r.role != role::SPECTATOR)
            {
                continue;
            }
            if self.ragdolls.vocalize_flamingo(
                net_id,
                now,
                is_alpha,
                vstate.position,
                &self.waypoints,
                world,
            ) {
                self.change_role_inner(
                    owner,
                    role_id,
                    players,
                    world,
                    server,
                    now,
                    &mut rand::thread_rng(),
                    false,
                    crate::roles::spawn_flags::ASSIGN_INVENTORY
                        | crate::roles::spawn_flags::SHOW_INTRO_SCREEN,
                    "scp1507",
                    "flamingo_revival",
                    |session, accepted, _, _| {
                        if accepted == role_id {
                            session.roles.entry(owner).or_default().spawn_reason =
                                change_reason::REVIVED;
                        }
                    },
                );
            }
        }
    }

    /// `TapeItem.ServerProcessCmd`: start the flamingo spawner if idle.
    pub fn start_flamingo_spawner(&mut self, alpha: ConnectionId) -> bool {
        if !crate::seasonal::scp1507_active(self.config.active_holiday) {
            return false;
        }
        if self.flamingo_spawner.state != SpawnerState::Idle {
            return false;
        }
        self.flamingo_spawner = FlamingoSpawner {
            state: SpawnerState::WaitForRespawnCycle,
            alpha: Some(alpha),
            elapsed: 0.0,
        };
        true
    }

    /// `TapeItem.ServerProcessCmd` for each pending tape use: decide success, send the
    /// public RPC (bool) and start the spawner.
    pub(super) fn process_tape_requests(&mut self, now: f64) {
        let requests = match &mut self.inventories {
            Some(inv) => inv.take_tape_requests(),
            None => return,
        };
        for (conn, serial) in requests {
            let held = self.inventories.as_ref().and_then(|inv| inv.current(conn));
            if held != Some((serial, crate::inventory::item::SCP1507_TAPE)) {
                continue;
            }
            let success = self.start_flamingo_spawner(conn);
            if let Some(inv) = &mut self.inventories {
                inv.push_effects(
                    conn,
                    serial,
                    crate::inventory::item::SCP1507_TAPE,
                    vec![crate::firearms::Effect::SerialRpc {
                        serial,
                        item_type: crate::inventory::item::SCP1507_TAPE,
                        to: crate::firearms::To::All,
                        payload: vec![success as u8],
                    }],
                );
            }
            let _ = now;
        }
    }

    /// `Scp1507Spawner.Update`: the state machine. Returns a log line on a state change.
    pub(super) fn update_flamingo_spawner(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Option<Log> {
        if !crate::seasonal::scp1507_active(self.config.active_holiday) {
            return None;
        }
        if matches!(
            self.flamingo_spawner.state,
            SpawnerState::Idle | SpawnerState::Spawned
        ) {
            return None;
        }
        self.flamingo_spawner.elapsed += f64::from(dt);
        let alpha = self.flamingo_spawner.alpha?;
        // The alpha leaving restores the spawner.
        if !self.roles.contains_key(&alpha) {
            self.flamingo_spawner = FlamingoSpawner::default();
            return Some("flamingo spawner restored (alpha left)".into());
        }
        let elapsed = self.flamingo_spawner.elapsed;
        match self.flamingo_spawner.state {
            SpawnerState::WaitForRespawnCycle => {
                // WaveManager.State == Idle: no wave animating.
                if self.waves.is_idle() {
                    self.flamingo_spawner.state = SpawnerState::WaitForSpectators;
                    self.waves
                        .set_all_intervals(SPAWN_WAVE_SET_TIME, MINIWAVE_TIMER_MULTIPLIER);
                }
                None
            }
            SpawnerState::WaitForSpectators => {
                if elapsed < MIN_SPAWN_DELAY {
                    return None;
                }
                let spectators = self
                    .roles
                    .iter()
                    .filter(|(c, r)| **c != alpha && r.role == role::SPECTATOR)
                    .count();
                let total = self.order.len().saturating_sub(2);
                let percent = if total == 0 {
                    1.0
                } else {
                    spectators as f32 / total as f32
                };
                if percent >= MIN_SPECTATORS_PERCENT || elapsed >= MAX_SPAWN_DELAY {
                    self.flamingo_spawner.elapsed = 0.0;
                    self.flamingo_spawner.state = SpawnerState::Spawning;
                    // BecomingFlamingo on the alpha.
                    self.effects.enable_until_disabled(
                        alpha,
                        Status::BecomingFlamingo,
                        self.simulation_now,
                        players,
                        world,
                    );
                }
                None
            }
            SpawnerState::Spawning => {
                if elapsed >= SPAWN_ANIM_DELAY {
                    if !self.spawn_flamingos(alpha, players, world, server, now) {
                        self.effects
                            .disable(alpha, Status::BecomingFlamingo, players, world);
                        self.flamingo_spawner = FlamingoSpawner::default();
                        return None;
                    }
                    self.flamingo_spawner.state = SpawnerState::Spawned;
                    return Some("the flamingo flock has spawned".into());
                }
                None
            }
            _ => None,
        }
    }

    /// `Scp1507Spawner.Spawn`: the alpha becomes AlphaFlamingo, every ready spectator a
    /// Flamingo; after a detonation they spawn at the surface spawnpoint.
    fn spawn_flamingos(
        &mut self,
        alpha: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let detonated =
            self.warhead.as_ref().is_some_and(|w| w.detonated()) || self.deadman.sequence_active();
        let mut rng = rand::thread_rng();
        // The alpha drops everything and becomes the AlphaFlamingo.
        if !self.change_role_inner(
            alpha,
            role::ALPHA_FLAMINGO,
            players,
            world,
            server,
            now,
            &mut rng,
            false,
            if detonated {
                crate::roles::spawn_flags::ALL & !crate::roles::spawn_flags::USE_SPAWNPOINT
            } else {
                crate::roles::spawn_flags::ALL
            },
            "scp1507",
            "alpha_flamingo",
            |session, accepted, world, server| {
                if accepted == role::ALPHA_FLAMINGO {
                    session.drop_items_at(
                        alpha,
                        session.position_of(alpha),
                        players,
                        world,
                        server,
                        now,
                        crate::inventory::item_event::DROP_ROLE_CHANGE,
                    );
                }
            },
        ) || self
            .role(alpha)
            .is_none_or(|s| s.role != role::ALPHA_FLAMINGO)
        {
            return false;
        }
        if let Some(r) = self.roles.get_mut(&alpha) {
            r.spawn_reason = change_reason::ITEM_USAGE;
        }
        let spectators: Vec<ConnectionId> = self
            .order
            .iter()
            .copied()
            .filter(|&c| {
                c != alpha
                    && self
                        .roles
                        .get(&c)
                        .is_some_and(|r| r.role == role::SPECTATOR)
            })
            .collect();
        for conn in spectators {
            if !self.set_role_with_flags_and_context(
                conn,
                role::FLAMINGO,
                if detonated {
                    crate::roles::spawn_flags::ALL & !crate::roles::spawn_flags::USE_SPAWNPOINT
                } else {
                    crate::roles::spawn_flags::ALL
                },
                players,
                world,
                server,
                now,
                &mut rng,
                "scp1507",
                "flamingo_spawn",
            ) || self.role(conn).is_none_or(|s| s.role != role::FLAMINGO)
            {
                continue;
            }
            if let Some(r) = self.roles.get_mut(&conn) {
                r.spawn_reason = change_reason::ITEM_USAGE;
            }
        }
        if detonated {
            for conn in std::iter::once(alpha).chain(
                self.roles
                    .iter()
                    .filter(|(_, r)| is_flamingo(r.role))
                    .map(|(&c, _)| c)
                    .collect::<Vec<_>>(),
            ) {
                self.teleport(conn, POST_DETONATION_SPAWNPOINT, server, now);
            }
        }
        true
    }
}
