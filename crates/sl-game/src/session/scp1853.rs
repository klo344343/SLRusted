//! `Session` integration for `Scp1853` and `Poisoned`: activation from `ItemType::SCP1853`, the
//! `Scp207` <-> `Scp1853` `Poisoned` conflict, the danger stacks and their `IsInView` checks,
//! the `Poisoned` tick curve with `TargetRpcReceivePulse`, and the RemoteAdmin `danger` report.

use sl_net::world::HOST_CONNECTION;
use sl_net::{ConnectionId, MirrorServer, world::World};

use super::{LineOfSightBatch, Session};
use crate::damage::{DamageHandler, Kind, translation};
use crate::effects::Effect;
use crate::geometry::{Camera, Vec3, angle_2d, dot, length, move_towards, normalized, sub};
use crate::inventory::item;
use crate::players::Players;
use crate::roles::{is_enemy, is_fpc, is_human, role};
use crate::scp1853::{self, PlayerDanger};
use crate::zones::zone;
use sl_physics::query_batch::{IndexedQuery, Query, QueryOwner, QueryResult, QueryView};

/// `VisionInformation.TargetOnTheSameFloor`'s threshold.
const SAME_FLOOR: f32 = 50.0;
/// `VisionInformation.IsInView`'s vision trigger distance, in and outside the Surface.
const INTERIOR_VISION: f32 = 30.0;
const SURFACE_VISION: f32 = 60.0;

/// One player as `VisionInformation.IsInView` sees them.
struct VisionTarget {
    conn: ConnectionId,
    role: i8,
    team: i32,
    position: Vec3,
    radius: f32,
    on_surface: bool,
}

/// `VisionInformation.IsInView(originHub, fpcRole)`: the target's capsule, the origin's camera,
/// `GetVisionInformation` and the line of sight on the vision mask. Darkness is not simulated;
/// `fog_hidden` carries `Scp244Utils.CheckVisibility` from the caller.
#[allow(clippy::too_many_arguments)]
fn is_in_view(
    camera: &Camera,
    x_screen_edge: f32,
    target: Vec3,
    radius: f32,
    on_surface: bool,
    physics: Option<&sl_physics::PhysicsWorld>,
    vision_mask: u32,
    fog_hidden: bool,
) -> bool {
    if fog_hidden {
        return false;
    }
    if (camera.position[1] - target[1]).abs() >= SAME_FLOOR {
        return false;
    }
    let direction = sub(target, camera.position);
    let distance = length(direction);
    let trigger = if on_surface {
        SURFACE_VISION
    } else {
        INTERIOR_VISION
    };
    if distance > trigger {
        return false;
    }
    let in_view = if distance < radius {
        // Inside the capsule's own radius only the hub's forward direction matters.
        dot(
            camera.body_forward(),
            normalized(sub(target, camera.position)),
        ) > 0.0
    } else {
        // `TargetInCustomViewDirection`.
        let mut local = camera.inverse_transform_point(target);
        local[0] = move_towards(local[0], 0.0, radius);
        local[1] = move_towards(local[1], 0.0, radius);
        angle_2d([0.0, 1.0], [local[0], local[2]]) < x_screen_edge
            && angle_2d([0.0, 1.0], [local[1], local[2]]) < crate::scp173::Y_SCREEN_EDGE
    };
    if !in_view {
        return false;
    }
    match physics {
        // `TargetVisibilityUnobstructed`.
        Some(physics) => !physics.linecast(camera.position, target, vision_mask),
        None => true,
    }
}

/// One effect owner's captured view for the visibility pass.
struct VisionOwner {
    conn: ConnectionId,
    camera: Camera,
    team: i32,
    owner: Option<QueryOwner>,
    /// Indices into the target list that passed the camera/range/fog filter, in order.
    candidates: Vec<usize>,
    /// Per-candidate line-of-sight flags when the combined batch succeeded.
    visible: Option<Vec<bool>>,
}

impl Session {
    /// `Scp1853Item.OnEffectsActivated`: `EnableEffect<Scp1853>()` is `ServerSetState(1, 0)`;
    /// `Scp1853.Enabled` starts the danger trackers over.
    pub(crate) fn on_scp1853_used(
        &mut self,
        conn: ConnectionId,
        now: f64,
        players: &Players,
        world: &mut World,
    ) {
        let was_off = self.effects.intensity(conn, Effect::Scp1853) == 0;
        self.effects
            .set_state(conn, Effect::Scp1853, 1, 0.0, now, players, world);
        if !was_off {
            return;
        }
        self.scp1853.enable(conn);
        // `IConflictableEffect.Init`: an enabled cola poisons instead of staying clean.
        if self.effects.intensity(conn, Effect::Scp207) > 0
            || self.effects.intensity(conn, Effect::AntiScp207) > 0
        {
            self.on_scp1853_cola_conflict(conn, now, players, world);
        }
    }

    /// `Scp1853.CheckConflicts` / `CokeBase.CheckConflicts`: a cola and the performance
    /// enhancer together force `Poisoned` to intensity 1 unless it is already on.
    pub(crate) fn on_scp1853_cola_conflict(
        &mut self,
        conn: ConnectionId,
        now: f64,
        players: &Players,
        world: &mut World,
    ) {
        if self.effects.intensity(conn, Effect::Poisoned) > 0 {
            return;
        }
        self.effects
            .change_state(conn, Effect::Poisoned, 1, now, players, world);
    }

    /// `PlayerDamagedDanger.UpdateState`: health damage in steps of 10 adds expiring stacks,
    /// except the damage SCP-049 deals and the pocket dimension's decay.
    pub(crate) fn on_scp1853_damaged(
        &mut self,
        victim: ConnectionId,
        _attacker: Option<ConnectionId>,
        handler: &DamageHandler,
        health_dealt: f32,
        now: f64,
    ) {
        if self.effects.intensity(victim, Effect::Scp1853) == 0 {
            return;
        }
        // `damageHandler is Scp049DamageHandler`.
        if matches!(handler.kind, Kind::Scp049 { .. }) {
            return;
        }
        if let Kind::Universal { translation, .. } = &handler.kind
            && *translation == translation::POCKET_DECAY
        {
            return;
        }
        if handler.attacker.is_some() && handler.attacker_role() == Some(role::SCP_106) {
            return;
        }
        self.scp1853
            .get_mut(victim)
            .damaged
            .on_damaged(health_dealt, now);
    }

    /// `Poisoned.OnTick`: 2 health that doubles every tick until it is clamped to `[2, 20]`,
    /// then `ServerSendPulse<Poisoned>` to the owner and its spectators.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_poisoned_tick(
        &mut self,
        conn: ConnectionId,
        tick_count: u32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        // `damagePerTick *= 2` happens after the hit and is clamped, so the first hits are
        // 2, 4, 8, 16 and 20 from there on.
        let damage = (2.0 * 2f32.powi(tick_count.min(5) as i32)).clamp(2.0, 20.0);
        let handler = DamageHandler::universal(damage, translation::POISONED);
        self.deal_damage(conn, handler, None, players, world, server, now);
        let spectators = players.get(conn).map_or_else(Vec::new, |player| {
            self.spectating.observers_of(player.net_id)
        });
        crate::effects::Effects::send_pulse(
            conn,
            &spectators,
            Effect::Poisoned,
            players,
            world,
            server,
            now,
        );
    }

    /// Every player with a first person role, as `VisionInformation.IsInView` needs them.
    ///
    /// `on_surface` is the expensive part (`TryRaycastRoom`'s vertical probes) and is prepared
    /// as one tagged batch. Positions already registered in the room grid skip the probes; any
    /// rejected batch falls back to the sequential `zone_at` path for the affected positions.
    fn vision_targets(
        &self,
        players: &Players,
        executor: Option<&mut dyn LineOfSightBatch>,
    ) -> Vec<VisionTarget> {
        let mut out = Vec::new();
        let mut unresolved = Vec::new();
        for &conn in &self.order {
            if conn == HOST_CONNECTION {
                continue;
            }
            let Some(state) = self.roles.get(&conn).filter(|r| r.is_alive()) else {
                continue;
            };
            if !is_fpc(state.role) {
                continue;
            }
            let Some(stats) = self.spawnpoints.stats(state.role as i32) else {
                continue;
            };
            let on_surface = match self.rooms.grid_zone(state.position) {
                Some(zone) => zone == zone::SURFACE,
                None => {
                    unresolved.push((out.len(), state.position, self.query_owner(conn, players)));
                    false
                }
            };
            out.push(VisionTarget {
                conn,
                role: state.role,
                team: self.spawnpoints.team(state.role as i32).unwrap_or(6),
                position: state.position,
                radius: stats.radius,
                on_surface,
            });
        }
        if unresolved.is_empty() {
            return out;
        }
        let Some(physics) = self.physics.as_ref() else {
            return out;
        };
        let mut zones: Vec<Option<i32>> = vec![None; unresolved.len()];
        let mut prepared = vec![false; unresolved.len()];
        if let Some(executor) = executor {
            let filter = crate::zones::Rooms::detection_mask(physics);
            let mut queries = Vec::with_capacity(unresolved.len() * 2);
            let mut owners = Vec::with_capacity(unresolved.len() * 2);
            let mut requests = Vec::with_capacity(unresolved.len());
            for (index, (_, position, owner)) in unresolved.iter().enumerate() {
                let Some(owner) = *owner else {
                    continue;
                };
                for dir in [[0.0, 1.0, 0.0], [0.0, -1.0, 0.0]] {
                    queries.push(IndexedQuery {
                        owner,
                        query: Query::Ray {
                            origin: *position,
                            dir,
                            max: crate::zones::Rooms::RAY_DISTANCE,
                            filter,
                        },
                    });
                    owners.push(owner);
                }
                requests.push(index);
            }
            // Small jobs keep the direct probe path: a scope and its bookkeeping cost more.
            let parallel = queries.len() >= sl_physics::query_batch::DEFAULT_PARALLEL_THRESHOLD
                && executor.parallel_visibility(queries.len());
            let mut start = 0;
            while start < queries.len() && parallel {
                let end = (start + sl_physics::query_batch::MAX_BATCH_QUERIES).min(queries.len());
                let query_chunk = &queries[start..end];
                let owner_chunk = &owners[start..end];
                let request_chunk = &requests[start / 2..end / 2];
                let batch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    executor.run_for(
                        super::PhysicsQueryPhase::VisionZone,
                        QueryView::new(physics),
                        query_chunk,
                    )
                }))
                .ok()
                .and_then(Result::ok);
                let Some(batch) = batch else {
                    break;
                };
                let mut expected = owner_chunk.iter();
                let committed = batch.commit_indexed(
                    physics,
                    |owner| expected.next() == Some(&owner),
                    |results| results,
                );
                let Ok(results) = committed else {
                    break;
                };
                if results.len() != query_chunk.len() {
                    break;
                }
                let mut chunk_zones = Vec::with_capacity(request_chunk.len());
                let mut valid = true;
                for (pair, &index) in request_chunk.iter().enumerate() {
                    let (target, _, owner) = unresolved[index];
                    if self.query_owner(out[target].conn, players) != owner {
                        valid = false;
                        break;
                    }
                    match (&results[pair * 2].result, &results[pair * 2 + 1].result) {
                        (QueryResult::Hit(up), QueryResult::Hit(down)) => {
                            let zone = up
                                .as_ref()
                                .and_then(|hit| self.rooms.zone_from_hit(hit))
                                .or_else(|| {
                                    down.as_ref().and_then(|hit| self.rooms.zone_from_hit(hit))
                                });
                            chunk_zones.push((index, zone));
                        }
                        _ => {
                            valid = false;
                            break;
                        }
                    }
                }
                if !valid {
                    break;
                }
                for (index, zone) in chunk_zones {
                    zones[index] = zone;
                    prepared[index] = true;
                }
                start = end;
            }
        }
        for (index, (target, position, _)) in unresolved.iter().enumerate() {
            if prepared[index] {
                out[*target].on_surface = zones[index] == Some(zone::SURFACE);
            } else {
                out[*target].on_surface =
                    self.rooms.zone_at(*position, Some(physics)) == zone::SURFACE;
            }
        }
        out
    }

    /// The generation-tagged owner of a player query.
    fn query_owner(&self, conn: ConnectionId, players: &Players) -> Option<QueryOwner> {
        let id = players.get(conn)?.net_id;
        let generation = u32::try_from(self.player_meta.incarnation(conn)?).ok()?;
        Some(QueryOwner::new(id, generation))
    }

    /// `ArmedEnemyDanger.IsArmed`: whether the inventory holds a firearm or the jailbird.
    fn is_armed(&self, conn: ConnectionId) -> bool {
        let Some(inv) = &self.inventories else {
            return false;
        };
        inv.items(conn).iter().any(|&(_, item_type)| {
            item_type == item::JAILBIRD || inv.firearms.is_firearm(item_type)
        })
    }

    /// `Scp1853.Update` on the server for every player with the effect on, once per tick.
    pub(crate) fn update_scp1853(
        &mut self,
        players: &Players,
        world: &mut World,
        now: f64,
        _dt: f32,
        mut los: Option<&mut dyn LineOfSightBatch>,
    ) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::SCP1853_VISION);
        let enabled = self.effects.owners(Effect::Scp1853, now);
        self.scp1853.retain_enabled(&enabled);
        if enabled.is_empty() {
            return;
        }
        // `WarheadDanger`: in progress and not detonated yet.
        let warhead = self
            .warhead
            .as_ref()
            .is_some_and(|warhead| warhead.in_progress() && !warhead.detonated());
        let vision_mask = self
            .physics
            .as_ref()
            .map_or(0, |physics| physics.layers().mask(&["Door", "Default"]));
        #[cfg(feature = "profiling")]
        let targets_span = sl_profiling::begin(sl_profiling::scopes::SCP1853_TARGETS);
        let targets = self.vision_targets(
            players,
            los.as_mut()
                .map(|executor| &mut **executor as &mut dyn LineOfSightBatch),
        );
        #[cfg(feature = "profiling")]
        drop(targets_span);
        // `ArmedEnemyDanger` reads the same inventory for every observer; resolve it once.
        let armed_targets: Vec<bool> = targets.iter().map(|t| self.is_armed(t.conn)).collect();
        let mut views: Vec<VisionOwner> = Vec::with_capacity(enabled.len());
        for &conn in &enabled {
            let Some(state) = self.roles.get(&conn).filter(|r| r.is_alive()) else {
                continue;
            };
            let camera = self.camera(conn, state);
            let x_screen_edge = self
                .x_screen_edges
                .get(&conn)
                .copied()
                .unwrap_or(crate::scp173::DEFAULT_X_SCREEN_EDGE);
            let team = self.spawnpoints.team(state.role as i32).unwrap_or(6);
            let candidates = targets
                .iter()
                .enumerate()
                .filter(|(_, target)| {
                    target.conn != conn
                        && is_in_view(
                            &camera,
                            x_screen_edge,
                            target.position,
                            target.radius,
                            target.on_surface,
                            None,
                            vision_mask,
                            self.searches
                                .fog_blocks_sight(camera.position, target.position, world),
                        )
                })
                .map(|(index, _)| index)
                .collect();
            views.push(VisionOwner {
                conn,
                camera,
                team,
                owner: self.query_owner(conn, players),
                candidates,
                visible: None,
            });
        }
        if let (Some(physics), Some(executor)) = (
            self.physics.as_ref(),
            los.as_mut()
                .map(|executor| &mut **executor as &mut dyn LineOfSightBatch),
        ) && let Some(flags) =
            self.batch_visibility(players, executor, physics, &views, &targets, vision_mask)
        {
            for (view, flags) in views.iter_mut().zip(flags) {
                view.visible = Some(flags);
            }
        }
        let mut updates = Vec::with_capacity(views.len());
        for view in views {
            let mut scp_encounters = Vec::new();
            let mut zombies = Vec::new();
            let mut armed = Vec::new();
            for (index, &target_index) in view.candidates.iter().enumerate() {
                let target = &targets[target_index];
                let is_visible = view.visible.as_ref().map_or_else(
                    || {
                        self.physics.as_ref().is_none_or(|physics| {
                            !physics.linecast(view.camera.position, target.position, vision_mask)
                        })
                    },
                    |flags| flags[index],
                );
                if !is_visible {
                    continue;
                }
                if target.role == role::SCP_049_2 {
                    zombies.push(target.conn);
                } else if target.team == 0 {
                    // `Team.SCPs` without the zombies.
                    scp_encounters.push(target.conn);
                } else if is_human(target.role)
                    && is_enemy(view.team, target.team)
                    && armed_targets[target_index]
                {
                    armed.push(target.conn);
                }
            }
            // `CorrodingDanger` watches `Corroding` and `PocketCorroding`; only the pocket
            // dimension's effect is ported.
            let corroding = self.effects.active(view.conn, Effect::PocketCorroding, now);
            // `CardiacArrestDanger` follows the effect; `RageTargetDanger` follows any living
            // SCP-096's `Scp096TargetsTracker`.
            let cardiac_arrest = self.effects.active(view.conn, Effect::CardiacArrest, now);
            let rage_target = self
                .scp096
                .values()
                .any(|scp| scp.targets.contains(&view.conn));
            updates.push((
                view.conn,
                warhead,
                corroding,
                cardiac_arrest,
                rage_target,
                scp_encounters,
                zombies,
                armed,
            ));
        }
        let mut intensities = Vec::with_capacity(updates.len());
        for (
            conn,
            warhead,
            corroding,
            cardiac_arrest,
            rage_target,
            scp_encounters,
            zombies,
            armed,
        ) in updates
        {
            let state: &mut PlayerDanger = self.scp1853.get_mut(conn);
            state.warhead.update(warhead, now);
            state.cardiac_arrest.update(cardiac_arrest, now);
            state.rage_target.update(rage_target, now);
            state.corroding.update(corroding, now);
            state.damaged.prune(now);
            state.scp_encounter.update(&scp_encounters, now);
            state.zombie_encounter.update(&zombies, now);
            state.armed_enemy.update(&armed, now);
            intensities.push((conn, state.intensity(now)));
        }
        for (conn, intensity) in intensities {
            if intensity > 0 && self.effects.intensity(conn, Effect::Scp1853) != intensity {
                self.effects
                    .set_state(conn, Effect::Scp1853, intensity, 0.0, now, players, world);
            }
        }
    }

    /// One tagged line-of-sight batch for every observer's candidate list. Inputs are
    /// read-only and results keep the request order; any rejected batch makes the caller use
    /// direct linecasts, like the previous per-chunk path.
    fn batch_visibility(
        &self,
        players: &Players,
        executor: &mut dyn LineOfSightBatch,
        physics: &sl_physics::PhysicsWorld,
        views: &[VisionOwner],
        targets: &[VisionTarget],
        mask: u32,
    ) -> Option<Vec<Vec<bool>>> {
        let mut requests = Vec::new();
        for (view_index, view) in views.iter().enumerate() {
            view.owner?;
            for &target_index in &view.candidates {
                requests.push((view_index, target_index));
            }
        }
        if requests.is_empty() {
            return Some(vec![Vec::new(); views.len()]);
        }
        // Small jobs keep the direct linecast path, as the previous per-chunk code did.
        if requests.len() < sl_physics::query_batch::DEFAULT_PARALLEL_THRESHOLD
            || !executor.parallel_visibility(requests.len())
        {
            return None;
        }
        let mut queries = Vec::with_capacity(requests.len());
        let mut owners = Vec::with_capacity(requests.len());
        for &(view_index, target_index) in &requests {
            let owner = self.query_owner(targets[target_index].conn, players)?;
            queries.push(IndexedQuery {
                owner,
                query: Query::Line {
                    from: views[view_index].camera.position,
                    to: targets[target_index].position,
                    filter: mask.into(),
                },
            });
            owners.push(owner);
        }
        let mut visible = Vec::with_capacity(requests.len());
        let mut start = 0;
        while start < queries.len() {
            let end = (start + sl_physics::query_batch::MAX_BATCH_QUERIES).min(queries.len());
            let query_chunk = &queries[start..end];
            let owner_chunk = &owners[start..end];
            let request_chunk = &requests[start..end];
            let batch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                executor.run_for(
                    super::PhysicsQueryPhase::VisionLine,
                    QueryView::new(physics),
                    query_chunk,
                )
            }))
            .ok()?
            .ok()?;
            let mut expected = owner_chunk.iter();
            let results = batch
                .commit_indexed(
                    physics,
                    |owner| expected.next() == Some(&owner),
                    |results| results,
                )
                .ok()?;
            if results.len() != query_chunk.len() {
                return None;
            }
            for ((result, &owner), &(view_index, target_index)) in
                results.iter().zip(owner_chunk).zip(request_chunk)
            {
                if self.query_owner(targets[target_index].conn, players) != Some(owner)
                    || self.query_owner(views[view_index].conn, players) != views[view_index].owner
                {
                    return None;
                }
                match result.result {
                    QueryResult::Flag(blocked) => visible.push(!blocked),
                    _ => return None,
                }
            }
            start = end;
        }
        let mut out: Vec<Vec<bool>> = views
            .iter()
            .map(|view| Vec::with_capacity(view.candidates.len()))
            .collect();
        let mut flags = visible.into_iter();
        for (view, owner) in views.iter().zip(&mut out) {
            for _ in &view.candidates {
                owner.push(flags.next()?);
            }
        }
        Some(out)
    }
    /// RemoteAdmin `danger` command report (`None` when `Scp1853` is not active on `target`).
    pub fn danger_info(
        &self,
        target: ConnectionId,
        display_name: &str,
        now: f64,
    ) -> Option<String> {
        let intensity = self.effects.intensity(target, Effect::Scp1853);
        if intensity == 0 {
            return None;
        }
        let mut text = format!(
            "{display_name} has <color=#65dbeb>{}</color> danger stacks. \
             <color=#80eb65>x{}</color> stat boost.",
            scp1853::current_danger(intensity),
            scp1853::stat_multiplier(intensity),
        );
        if let Some(state) = self.scp1853.get(target) {
            for (kind, value, remaining) in state.active(now) {
                text.push_str(&format!(
                    "\n- <color=#f59e42>{}:</color> {value} danger stacks \
                     <color=#65aeeb>({remaining}s left)</color>",
                    kind.name()
                ));
            }
        }
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;
    use crate::inventory::Inventories;
    use crate::player::{PlayerConfig, PlayerFactory};
    use crate::spawnpoints::{HumanRoleData, RoleSpawnpoints};
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use sl_mapgen::{MapGenData, MapGenerator};
    use sl_net::ServerConfig;
    use sl_physics::PhysicsWorld;
    use sl_physics::query_batch::{
        Batch, BatchConfig, IndexedQuery, IndexedResult, QueryBatch, QueryBatchError, QueryView,
        SequentialExecutor,
    };
    use sl_proto::{Schema, Templates};

    /// Runs the prepared queries on the caller's thread, so the test compares the batched
    /// decision path with the direct one without a worker pool.
    struct InlineBatch {
        fail: bool,
        calls: usize,
        queries: usize,
        zone_calls: usize,
        line_calls: usize,
    }

    impl LineOfSightBatch for InlineBatch {
        fn parallel_physics_queries(&self, _candidates: usize) -> bool {
            true
        }

        fn parallel_visibility(&self, _queries: usize) -> bool {
            true
        }

        fn run(
            &mut self,
            view: QueryView<'_>,
            queries: &[IndexedQuery],
        ) -> Result<Batch<Vec<IndexedResult>>, QueryBatchError> {
            self.run_for(super::super::PhysicsQueryPhase::VisionLine, view, queries)
        }

        fn run_for(
            &mut self,
            phase: super::super::PhysicsQueryPhase,
            view: QueryView<'_>,
            queries: &[IndexedQuery],
        ) -> Result<Batch<Vec<IndexedResult>>, QueryBatchError> {
            self.calls += 1;
            self.queries += queries.len();
            match phase {
                super::super::PhysicsQueryPhase::VisionZone => self.zone_calls += 1,
                super::super::PhysicsQueryPhase::VisionLine => self.line_calls += 1,
                _ => {}
            }
            if self.fail {
                return Err(QueryBatchError::ExecutorPanic);
            }
            let executor = SequentialExecutor;
            QueryBatch::with_config(
                view,
                &executor,
                BatchConfig {
                    parallel_at: 2,
                    ..Default::default()
                },
            )
            .run_indexed_sequential(queries)
        }
    }

    fn empty_physics() -> PhysicsWorld {
        let mut names = vec![String::new(); 32];
        names[0] = "Default".into();
        names[14] = "Glass".into();
        names[15] = "Door".into();
        PhysicsWorld::new(
            sl_physics::Layers {
                names,
                collision_matrix: vec![u32::MAX; 32],
            },
            Vec::new(),
            Vec::new(),
        )
    }

    struct Fixture {
        schema: Arc<Schema>,
        templates: Templates,
        facility: sl_mapgen::Facility,
        roles: Vec<HumanRoleData>,
        items: crate::inventory::ItemData,
    }

    impl Fixture {
        fn load() -> Option<Self> {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
            if !root.join("world/items.json").exists() {
                return None;
            }
            let schema = Arc::new(Schema::load(&root.join("schema/schema.json")).unwrap());
            let templates = Templates::load(&schema, &root.join("world/identities.json")).unwrap();
            let items = crate::inventory::ItemData::parse(
                &std::fs::read_to_string(root.join("world/items.json")).unwrap(),
            )
            .unwrap();
            let map_data = MapGenData::load(root.join("world/mapgen.json")).unwrap();
            let facility = MapGenerator::new(&map_data).unwrap().generate(12345);
            let roles: Vec<HumanRoleData> = serde_json::from_str(
                &std::fs::read_to_string(root.join("world/roles.json")).unwrap(),
            )
            .unwrap();
            Some(Self {
                schema,
                templates,
                facility,
                roles,
                items,
            })
        }

        fn session(&self, seed: u64) -> Session {
            let mut rng = StdRng::seed_from_u64(seed);
            let mut session = Session::new(
                super::super::SessionConfig::default(),
                self.schema.clone(),
                RoleSpawnpoints::new(&self.roles, &self.facility, &mut rng),
                crate::waypoints::Waypoints::from_net_ids(vec![]),
                None,
                20,
            );
            session.set_inventories(Inventories::new(self.items.clone()));
            session
        }
    }

    fn snapshot(session: &Session, now: f64) -> (u8, String) {
        (
            session
                .scp1853
                .get(1)
                .map_or(0, |state| state.intensity(now)),
            session.danger_info(1, "unit", now).unwrap_or_default(),
        )
    }

    fn prepare(f: &Fixture, seed: u64) -> (Session, Players, World, MirrorServer) {
        let mut rng = StdRng::seed_from_u64(seed);
        let schema = f.schema.clone();
        let mut session = f.session(seed);
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut players = Players::new(
            PlayerFactory::new(schema, &f.templates, PlayerConfig::default(), 0).unwrap(),
            "salt".into(),
        );
        players.spawn_host(&mut world, &mut server, 0.0).unwrap();
        for conn in 1..=21 {
            server.on_connected(conn, 0.0);
            players
                .on_add_player(&mut world, &mut server, conn, 0.0)
                .unwrap()
                .unwrap();
            session.on_player_added(conn);
            let role = match conn {
                1 => role::FACILITY_GUARD,
                conn if conn % 2 == 0 => role::CLASS_D,
                _ => role::SCIENTIST,
            };
            session.set_role(conn, role, &players, &mut world, &mut server, 0.0, &mut rng);
        }
        for conn in 1..=21 {
            if let Some(fpc) = session.fpc.get_mut(&conn) {
                // Level view along +Z: the default vertical angle is -88 degrees.
                fpc.rot_h = 0;
                fpc.rot_v = 32768;
            }
        }
        session.set_physics(empty_physics(), &world);
        for conn in 1..=21 {
            let position = if conn == 1 {
                [777.0, 1.0, 777.0]
            } else {
                [777.0, 1.0, 783.0]
            };
            session.roles.get_mut(&conn).unwrap().position = position;
        }
        session
            .effects
            .set_state(1, Effect::Scp1853, 1, 0.0, 1.0, &players, &mut world);
        (session, players, world, server)
    }

    #[test]
    fn batched_visibility_matches_the_direct_path() {
        let Some(f) = Fixture::load() else {
            return;
        };
        let (mut prepared, players, mut world, _server) = prepare(&f, 7);
        let (mut direct, _, mut direct_world, _) = prepare(&f, 7);
        let mut executor = InlineBatch {
            fail: false,
            calls: 0,
            queries: 0,
            zone_calls: 0,
            line_calls: 0,
        };
        for tick in 0..4 {
            let now = 1.0 + tick as f64;
            prepared.update_scp1853(&players, &mut world, now, 0.0, Some(&mut executor));
            direct.update_scp1853(&players, &mut direct_world, now, 0.0, None);
            assert_eq!(
                snapshot(&prepared, now),
                snapshot(&direct, now),
                "tick {tick}"
            );
        }
        assert!(executor.calls > 0, "the prepared path must run");
        assert!(
            executor.queries >= 4,
            "zone probes and line-of-sight queries must reach the executor"
        );
        assert!(executor.zone_calls > 0, "zone probes must be batched");
        assert!(
            executor.line_calls > 0,
            "the direct path must not be used when the batch succeeds"
        );
    }

    #[test]
    fn a_rejected_batch_falls_back_to_the_direct_path() {
        let Some(f) = Fixture::load() else {
            return;
        };
        let (mut fallback, players, mut world, _server) = prepare(&f, 9);
        let (mut reference, _, mut reference_world, _) = prepare(&f, 9);
        let mut rejected = InlineBatch {
            fail: true,
            calls: 0,
            queries: 0,
            zone_calls: 0,
            line_calls: 0,
        };
        for tick in 0..3 {
            let now = 1.0 + tick as f64;
            fallback.update_scp1853(&players, &mut world, now, 0.0, Some(&mut rejected));
            reference.update_scp1853(&players, &mut reference_world, now, 0.0, None);
            assert_eq!(
                snapshot(&fallback, now),
                snapshot(&reference, now),
                "rejected batch tick {tick}"
            );
        }
        assert!(rejected.calls > 0);
    }
}
