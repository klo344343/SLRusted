//! `Locker`s: the lockers built into rooms and those the structure distributor places (gun
//! lockers, SCP pedestals, wall medkits, the experimental weapon locker...). Players open their
//! chambers with the chamber's permissions; the items inside stay locked until the chamber is
//! first opened, and some are only spawned then.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use mirror_proto::{NetworkWriter, RemoteCall, function_hash};
use serde::Deserialize;
use sl_mapgen::data::LockerData;
use sl_mapgen::pickups::{LockerRef, SpawnedPickup};
use sl_mapgen::{Facility, MapGenData, SpawnedStructure};
use sl_net::MirrorServer;
use sl_net::server::RELIABLE;
use sl_net::world::World;
use sl_physics::PanelMotion;
use sl_physics::math::{Affine, q_rebased};
use sl_proto::ObjectTemplate;
use sl_proto::templates::DoorCompiledCurves;

use crate::door_curves::Playback;
use crate::doors::{Interactor, MAX_DISTANCE, PermissionFeedback, check_permissions};
use crate::geometry::{add, multiply, rotate};
use crate::locker_curves::ChamberCurves;

const RPC_DENIED: &str = "System.Void MapGeneration.Distributors.Locker::RpcPlayDenied(System.Byte,Interactables.Interobjects.DoorUtils.DoorPermissionFlags)";
/// `Locker.DeniedCooldownDuration`.
const DENIED_COOLDOWN: f64 = 1.0;

/// What a chamber interaction did.
#[derive(Clone, Debug, PartialEq)]
pub enum LockerInteraction {
    /// Not a locker chamber the player can use now (too far, animating, no door).
    Ignored,
    Denied,
    Toggled {
        chamber: usize,
        open: bool,
        /// On the chamber's first opening (`OnFirstTimeOpen`): the pickups inside to unlock and
        /// the ones held back to spawn now.
        unlock: Vec<u32>,
        spawn: Vec<SpawnedPickup>,
    },
}

struct Chamber {
    permissions: u16,
    /// `AnimatorSet`: chambers without a door are open from the start and cannot be toggled.
    has_door: bool,
    animation_time: f64,
    open: bool,
    ever_opened: bool,
    /// `CanInteract`: the door animation ends.
    busy_until: f64,
    /// `Content`: pickups spawned in the chamber.
    content: Vec<u32>,
    /// `ToBeSpawned`: pickups spawned on the first opening.
    held_back: Vec<SpawnedPickup>,
    /// The flap's animation, when the extracted data has one (the colliders stay closed otherwise).
    anim: Option<ChamberAnim>,
}

/// A chamber's flap animation: the clip's two durations, the panels it moves and the progress the
/// server has interpolated so far (0 closed, 1 open). When the extracted streamed curves can be
/// evaluated, `native`/`playback` drive the exact pose instead; `progress` is still maintained for
/// the physics-state bookkeeping.
#[derive(Debug)]
struct ChamberAnim {
    open_time: f32,
    close_time: f32,
    /// The collision group of the chamber's moving colliders (see `LockerPanelSet`).
    group: u32,
    panels: Vec<LockerPanel>,
    progress: f32,
    target: f32,
    /// Exact streamed-curve evaluation, when the chamber's clips support it.
    native: Option<NativeChamber>,
    /// Animator state timing for `native`.
    playback: Option<Playback>,
    pickup_waypoint: Option<PickupWaypoint>,
}

/// A chamber's validated native curves and the world placement of its identity root.
#[derive(Clone, Debug)]
struct NativeChamber {
    curves: ChamberCurves,
    root: Affine,
    /// Prefab-relative prefix the collision world's collider paths start with.
    prefix: String,
}

/// What changed for one collision group: the linear flap progress or the exact panel motions.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LockerPhysicsChange {
    Linear(f32),
    Native(Vec<(String, Affine)>),
}

impl ChamberAnim {
    /// The full prefab paths of the animated panels and their world motions for the current state.
    fn native_motions(&self) -> Option<Vec<(String, Affine)>> {
        let native = self.native.as_ref()?;
        let playback = self.playback.as_ref()?;
        let motions = native.curves.motions(playback, native.root)?;
        Some(
            motions
                .into_iter()
                .map(|(path, motion)| (format!("{}{path}", native.prefix), motion))
                .collect(),
        )
    }

    /// The collision update for this chamber's current state.
    fn change(&self) -> LockerPhysicsChange {
        self.native_motions()
            .map_or(LockerPhysicsChange::Linear(self.progress), |motions| {
                LockerPhysicsChange::Native(motions)
            })
    }
}

/// A locker's interactable collider: the chamber it opens, its world point at the closed pose and
/// the hierarchy path that says which animated panels it rides.
struct LockerCollider {
    chamber: u8,
    point: [f32; 3],
    path: String,
}

struct Locker {
    /// The `Locker` component (the one with `OpenedChambers`).
    component: usize,
    opened_index: usize,
    /// `CheckTogglePerms` is always false: the Micro-HID pedestal never opens.
    toggleable: bool,
    chambers: Vec<Chamber>,
    /// Interactable colliders, the collider id being the chamber index.
    colliders: Vec<LockerCollider>,
    denied_until: f64,
}

#[derive(Default)]
pub struct Lockers {
    lockers: HashMap<u32, Locker>,
    by_ref: HashMap<LockerRef, u32>,
    /// Micro-HID pedestals by the net id of the door that unlocks their Micro-HID.
    hid_doors: HashMap<u32, u32>,
    /// The animated flaps of the map's lockers (`locker_anim.json`), by prefab and chamber.
    panels: LockerPanelSet,
    moving_flaps: BTreeSet<(u32, usize)>,
    changed_flaps: BTreeMap<u32, LockerPhysicsChange>,
}

impl Lockers {
    /// Registers a spawned locker. Chambers without a door count as opened. `instance` names this
    /// locker among the map's placements (`room:<room>/<path>#<room index>`,
    /// `structure:<prefab>#<index>`), which is what `LockerPanelSet` entries are keyed by.
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        net_id: u32,
        reference: LockerRef,
        data: &LockerData,
        t: &ObjectTemplate,
        world_position: [f32; 3],
        world_rotation: [f32; 4],
        instance: &str,
    ) -> bool {
        let Some((component, opened_index)) = t
            .behaviours
            .iter()
            .enumerate()
            .find_map(|(i, b)| b.sync_var_index("OpenedChambers").map(|v| (i, v)))
        else {
            return false;
        };
        let script = &t.behaviours[component].script;
        let colliders = t
            .colliders
            .iter()
            .filter(|c| c.target.as_ref().is_some_and(|tg| &tg.script == script))
            .map(|c| {
                // The extracted point is in identity-root space with the root's scale ignored.
                let scaled = [
                    c.point[0] * t.local_scale[0],
                    c.point[1] * t.local_scale[1],
                    c.point[2] * t.local_scale[2],
                ];
                LockerCollider {
                    chamber: c.collider_id,
                    point: add(world_position, rotate(world_rotation, scaled)),
                    path: c.path.clone(),
                }
            })
            .collect();
        if let Some(previous) = self.lockers.get(&net_id) {
            self.moving_flaps.retain(|&(id, _)| id != net_id);
            for anim in previous
                .chambers
                .iter()
                .filter_map(|chamber| chamber.anim.as_ref())
            {
                self.changed_flaps.remove(&anim.group);
            }
        }
        let chambers: Vec<_> = data
            .chambers
            .iter()
            .enumerate()
            .map(|(index, c)| Chamber {
                permissions: c.required_permissions as u16,
                has_door: c.has_animator,
                animation_time: c.animation_time as f64,
                open: !c.has_animator,
                ever_opened: !c.has_animator,
                busy_until: 0.0,
                content: Vec::new(),
                held_back: Vec::new(),
                anim: self.panels.chamber(instance, index),
            })
            .collect();
        for anim in chambers.iter().filter_map(|chamber| chamber.anim.as_ref()) {
            self.changed_flaps.insert(anim.group, anim.change());
        }
        self.lockers.insert(
            net_id,
            Locker {
                component,
                opened_index,
                toggleable: !data.is_micro_hid_pedestal(),
                chambers,
                colliders,
                denied_until: 0.0,
            },
        );
        self.by_ref.insert(reference, net_id);
        true
    }

    /// The net id of a spawned locker.
    pub fn net_id(&self, reference: LockerRef) -> Option<u32> {
        self.by_ref.get(&reference).copied()
    }

    pub fn len(&self) -> usize {
        self.lockers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lockers.is_empty()
    }

    pub fn handles(&self, net_id: u32) -> bool {
        self.lockers.contains_key(&net_id)
    }

    /// A pickup spawned in a chamber (`Content`).
    pub fn add_content(&mut self, reference: LockerRef, chamber: usize, pickup: u32) {
        if let Some(c) = self.chamber_mut(reference, chamber) {
            c.content.push(pickup);
        }
    }

    /// Whether this is a `MicroHIDPedestal` (its chamber never toggles).
    pub fn is_micro_hid_pedestal(&self, reference: LockerRef) -> bool {
        self.by_ref
            .get(&reference)
            .and_then(|net_id| self.lockers.get(net_id))
            .is_some_and(|l| !l.toggleable)
    }

    /// A pickup held back until the chamber first opens (`SpawnOnFirstChamberOpening`).
    pub fn hold_back(&mut self, reference: LockerRef, chamber: usize, pickup: SpawnedPickup) {
        if let Some(c) = self.chamber_mut(reference, chamber) {
            c.held_back.push(pickup);
        }
    }

    /// `MicroHIDPedestal._hidDoor`: the door that unlocks this pedestal's Micro-HID.
    pub fn set_hid_door(&mut self, pedestal: u32, door: u32) {
        self.hid_doors.insert(door, pedestal);
    }

    /// `MicroHIDPedestal.UpdateLockStatus`: when a pedestal's door opens, its Micro-HID is
    /// unlocked (once). Returns the pickups to unlock.
    pub fn on_door_opened(&mut self, door: u32) -> Vec<u32> {
        let Some(pedestal) = self.hid_doors.remove(&door) else {
            return Vec::new();
        };
        self.lockers
            .get(&pedestal)
            .map(|l| l.chambers.iter().flat_map(|c| c.content.clone()).collect())
            .unwrap_or_default()
    }

    /// A collected or destroyed pickup leaves its chamber.
    pub fn forget_pickup(&mut self, pickup: u32) {
        for l in self.lockers.values_mut() {
            for c in &mut l.chambers {
                c.content.retain(|p| *p != pickup);
            }
        }
    }

    /// Removes `pickup` from its chamber and, if it was a `MicroHIDPedestal`, marks chamber 0
    /// opened (`OpenedChambers = 1`) on `world`.
    pub fn forget_pickup_in_world(&mut self, world: &mut World, pickup: u32) {
        for (&net_id, l) in &mut self.lockers {
            let mut removed = false;
            for c in &mut l.chambers {
                let before = c.content.len();
                c.content.retain(|p| *p != pickup);
                removed |= c.content.len() != before;
            }
            if removed && !l.toggleable {
                if let Some(c) = l.chambers.first_mut() {
                    c.open = true;
                    c.ever_opened = true;
                }
                if let Some(o) = world.get_mut(net_id) {
                    o.components[l.component]
                        .state_mut()
                        .sync_vars
                        .set(l.opened_index, 1u16.to_le_bytes().to_vec());
                }
            }
        }
    }

    fn chamber_mut(&mut self, reference: LockerRef, chamber: usize) -> Option<&mut Chamber> {
        let net_id = self.by_ref.get(&reference)?;
        self.lockers.get_mut(net_id)?.chambers.get_mut(chamber)
    }

    /// `Locker.ServerInteract` (`CmdServerInteract` with the chamber as the collider id), with
    /// the player's permissions from the held keycard.
    #[allow(clippy::too_many_arguments)]
    pub fn interact_with_feedback(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        net_id: u32,
        collider_id: u8,
        player: Interactor,
        now: f64,
    ) -> (LockerInteraction, Option<PermissionFeedback>) {
        let metadata = self.lockers.get(&net_id).and_then(|locker| {
            let chamber = locker.chambers.get(usize::from(collider_id))?;
            (locker.toggleable && !player.bypass && chamber.permissions != 0)
                .then_some((chamber.permissions, now >= locker.denied_until))
        });
        let result = self.interact(world, server, net_id, collider_id, player, now);
        let feedback = metadata.and_then(|(required, denial_ready)| {
            let success = match &result {
                LockerInteraction::Toggled { .. } => true,
                LockerInteraction::Denied if denial_ready => false,
                _ => return None,
            };
            Some(PermissionFeedback {
                required,
                success,
                requester: None,
            })
        });
        (result, feedback)
    }

    /// The interaction without the optional permission-provider feedback.
    pub fn interact(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        net_id: u32,
        collider_id: u8,
        player: Interactor,
        now: f64,
    ) -> LockerInteraction {
        let Some(l) = self.lockers.get_mut(&net_id) else {
            return LockerInteraction::Ignored;
        };
        // InteractableCollider + StandardDistanceVerification.
        let Some(collider) = l.colliders.iter().find(|c| c.chamber == collider_id) else {
            return LockerInteraction::Ignored;
        };
        let point = collider.point;
        let distance = (0..3)
            .map(|k| (player.position[k] - point[k]).powi(2))
            .sum::<f32>()
            .sqrt();
        if !player.alive || distance > MAX_DISTANCE {
            return LockerInteraction::Ignored;
        }
        let index = collider_id as usize;
        // Chambers.TryGet + CanInteract.
        let Some(chamber) = l.chambers.get_mut(index) else {
            return LockerInteraction::Ignored;
        };
        if !chamber.has_door || now < chamber.busy_until {
            return LockerInteraction::Ignored;
        }
        // LockerChamber.CheckPermissions: every required permission (none needed if none set).
        let allowed =
            l.toggleable && check_permissions(chamber.permissions, true, player.permissions);
        if !allowed {
            if now >= l.denied_until {
                l.denied_until = now + DENIED_COOLDOWN;
                let mut w = NetworkWriter::new();
                w.write_u8(collider_id).write_u16(player.permissions);
                let call = RemoteCall {
                    net_id,
                    component_index: l.component as u8,
                    function_hash: function_hash(RPC_DENIED),
                    payload: w.into_bytes(),
                };
                world.send_rpc(server, call, true, RELIABLE, now);
            }
            return LockerInteraction::Denied;
        }
        // LockerChamber.SetDoor: the animator's `isOpen` bool, and `TargetCooldown` for CanInteract.
        chamber.open = !chamber.open;
        chamber.busy_until = now + chamber.animation_time;
        if let Some(anim) = &mut chamber.anim {
            anim.target = if chamber.open { 1.0 } else { 0.0 };
            if let Some(playback) = &mut anim.playback {
                playback.begin(chamber.open);
            }
            if anim.playback.is_some() || anim.progress != anim.target {
                self.moving_flaps.insert((net_id, index));
            } else {
                self.moving_flaps.remove(&(net_id, index));
            }
        }
        let (mut unlock, mut spawn) = (Vec::new(), Vec::new());
        if chamber.open && !chamber.ever_opened {
            chamber.ever_opened = true;
            unlock = chamber.content.clone();
            spawn = std::mem::take(&mut chamber.held_back);
        }
        let open = chamber.open;
        // RefreshOpenedSyncvar: a bit per open chamber.
        let opened = l
            .chambers
            .iter()
            .enumerate()
            .filter(|(_, c)| c.open)
            .fold(0u16, |m, (i, _)| m | (1 << i));
        if let Some(o) = world.get_mut(net_id) {
            o.components[l.component]
                .state_mut()
                .sync_vars
                .set(l.opened_index, opened.to_le_bytes().to_vec());
        }
        LockerInteraction::Toggled {
            chamber: index,
            open,
            unlock,
            spawn,
        }
    }

    /// Every locker's net id.
    pub fn ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.lockers.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// A locker's chambers: (required permissions, has a door, pickups inside).
    pub fn chambers(&self, net_id: u32) -> Vec<(u16, bool, Vec<u32>)> {
        self.lockers.get(&net_id).map_or_else(Vec::new, |l| {
            l.chambers
                .iter()
                .map(|c| (c.permissions, c.has_door, c.content.clone()))
                .collect()
        })
    }

    /// Where a chamber's interactable collider is right now: an open flap carries its own button
    /// with it, exactly like `InteractableCollider.transform.position` in the original.
    pub fn chamber_point(&self, net_id: u32, chamber: u8) -> Option<[f32; 3]> {
        let l = self.lockers.get(&net_id)?;
        let collider = l.colliders.iter().find(|c| c.chamber == chamber)?;
        let Some(anim) = l
            .chambers
            .get(usize::from(chamber))
            .and_then(|c| c.anim.as_ref())
        else {
            return Some(collider.point);
        };
        if let Some(motions) = anim.native_motions() {
            // Prefer a collider that actually rides a motion (15.0 pedestals list the
            // static keypad before the moving door); fall back to the first collider.
            let mut best: Option<(&LockerCollider, &Affine)> = None;
            let mut best_len = 0;
            for candidate in l.colliders.iter().filter(|c| c.chamber == chamber) {
                if let Some((path, motion)) = motions
                    .iter()
                    .filter(|(path, _)| panel_matches_path(path, &candidate.path))
                    .max_by_key(|(path, _)| path.len())
                    && path.len() > best_len
                {
                    best_len = path.len();
                    best = Some((candidate, motion));
                }
            }
            if let Some((candidate, motion)) = best {
                return Some(motion.point(candidate.point));
            }
            let longest = motions
                .iter()
                .filter(|(path, _)| panel_matches_path(path, &collider.path))
                .max_by_key(|(path, _)| path.len());
            return Some(
                longest.map_or(collider.point, |(_, motion)| motion.point(collider.point)),
            );
        }
        if anim.progress == 0.0 {
            return Some(collider.point);
        }
        let panels: Vec<&LockerPanel> = anim.panels.iter().collect();
        let Some((_, motions, _)) = matching_motions(&panels, &collider.path) else {
            return Some(collider.point);
        };
        let pose = sl_physics::panel_pose(&motions, [0.0; 3], anim.progress);
        Some(pose.point(collider.point))
    }

    /// The `LockerWaypoint` pose follows the same Animator state as the door, but does not
    /// depend on whether the collision groups have been installed or consumed this tick.
    pub(crate) fn pickup_waypoint_frame(
        &self,
        net_id: u32,
        chamber: usize,
    ) -> Option<(crate::waypoints::LockerFrame, f64)> {
        let chamber = self.lockers.get(&net_id)?.chambers.get(chamber)?;
        let anim = chamber.anim.as_ref()?;
        let waypoint = anim.pickup_waypoint.as_ref()?;
        let motions = anim.native_motions()?;
        let (_, motion) = motions
            .iter()
            .filter(|(path, _)| {
                waypoint.path == *path
                    || waypoint
                        .path
                        .strip_prefix(path)
                        .is_some_and(|tail| tail.starts_with('/'))
            })
            .max_by_key(|(path, _)| path.len())?;
        Some((
            crate::waypoints::LockerFrame {
                pose: motion.then(&waypoint.closed),
                center: waypoint.center,
                extents: waypoint.extents,
            },
            chamber.busy_until,
        ))
    }

    /// Current animated transform used by the chamber's pickup waypoint.
    pub fn pickup_waypoint_pose(&self, net_id: u32, chamber: usize) -> Option<Affine> {
        self.pickup_waypoint_frame(net_id, chamber)
            .map(|(frame, _)| frame.pose)
    }

    /// Advances flaps from `LockerChamber.SetDoor` until the clip reaches its target.
    pub fn update(&mut self, dt: f32) {
        self.moving_flaps.retain(|&(net_id, index)| {
            let Some(anim) = self
                .lockers
                .get_mut(&net_id)
                .and_then(|locker| locker.chambers.get_mut(index))
                .and_then(|chamber| chamber.anim.as_mut())
            else {
                return false;
            };
            let before = anim.progress;
            let native = matches!((&anim.native, &anim.playback), (Some(_), Some(_)));
            if let (Some(native), Some(playback)) = (&anim.native, &mut anim.playback) {
                let curves = native.curves.compiled();
                playback.advance(curves, dt);
                let (_, _, target_open, time, _) = playback.state(curves);
                let time = time.clamp(0.0, 1.0);
                anim.progress = if target_open { time } else { 1.0 - time };
            } else if before < anim.target {
                anim.progress = (before + dt / anim.open_time.max(1e-3)).min(anim.target);
            } else if before > anim.target {
                anim.progress = (before - dt / anim.close_time.max(1e-3)).max(anim.target);
            }
            // A native transition keeps blending after its state time reaches the clip's end
            // (the medkit and rifle-rack clips finish before their cross-fade does), so publish
            // every tick while the Animator is moving, not only when `progress` still changes.
            if anim.progress != before || native {
                self.changed_flaps.insert(anim.group, anim.change());
            }
            if native {
                anim.playback
                    .as_ref()
                    .is_some_and(|playback| !playback.settled_at_target())
            } else {
                anim.progress != anim.target
            }
        });
    }

    /// Ordered collision changes for the query world and rigid bodies.
    pub(crate) fn take_physics_changes(&mut self) -> BTreeMap<u32, LockerPhysicsChange> {
        std::mem::take(&mut self.changed_flaps)
    }

    pub(crate) fn refresh_physics(&mut self) {
        self.changed_flaps = self.flap_changes().collect();
    }

    /// Every animated chamber's collision group and flap progress.
    pub fn physics_states(&self) -> Vec<(u32, f32)> {
        let mut out: Vec<_> = self.flap_states().collect();
        out.sort_by_key(|(group, _)| *group);
        out
    }

    fn flap_states(&self) -> impl Iterator<Item = (u32, f32)> + '_ {
        self.lockers
            .values()
            .flat_map(|locker| &locker.chambers)
            .filter_map(|chamber| chamber.anim.as_ref())
            .map(|anim| (anim.group, anim.progress))
    }

    fn flap_changes(&self) -> impl Iterator<Item = (u32, LockerPhysicsChange)> + '_ {
        self.lockers
            .values()
            .flat_map(|locker| &locker.chambers)
            .filter_map(|chamber| chamber.anim.as_ref())
            .map(|anim| (anim.group, anim.change()))
    }

    /// The collision group of a chamber's flap, when its data has one.
    pub fn panel_group(&self, net_id: u32, chamber: u8) -> Option<u32> {
        self.lockers
            .get(&net_id)?
            .chambers
            .get(usize::from(chamber))?
            .anim
            .as_ref()
            .map(|anim| anim.group)
    }

    /// Installs the map's animated chambers (built before the collision world).
    pub fn set_panels(&mut self, panels: LockerPanelSet) {
        self.panels = panels;
    }

    /// The panels handed to the collision world (`Extras::locker_panels`).
    pub fn panels(&self) -> &[LockerPanel] {
        self.panels.panels()
    }

    /// `OpenedChambers` of a locker.
    pub fn opened(&self, world: &World, net_id: u32) -> Option<u16> {
        let l = self.lockers.get(&net_id)?;
        let bytes = world.get(net_id)?.components[l.component]
            .state()
            .sync_vars
            .get(l.opened_index)
            .to_vec();
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }
}

/// `locker_anim.json`: the animated chambers of the locker prefabs, in the locker identity root's
/// space (the extractor's `lockers` target).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct LockerAnimations {
    #[serde(default)]
    prefabs: Vec<PrefabAnimation>,
}

#[derive(Clone, Debug, Deserialize)]
struct PrefabAnimation {
    object: String,
    #[serde(default)]
    chambers: Vec<ChamberAnimation>,
}

#[derive(Clone, Debug, Deserialize)]
struct ChamberAnimation {
    /// Path relative to the locker's identity root (`Pedestal`, `LockerGFX/Large Chamber`, ...).
    path: String,
    open_time: f32,
    close_time: f32,
    #[serde(default)]
    panels: Vec<PanelCurve>,
    /// The Animator's streamed curves, when the extractor decoded them (locker data only).
    #[serde(default)]
    compiled_curves: Option<DoorCompiledCurves>,
    #[serde(default)]
    pickup_waypoint: Option<PickupWaypointData>,
}

/// Authored `LockerWaypoint` frame, separate from the collision panels.
#[derive(Clone, Debug, Deserialize)]
struct PickupWaypointData {
    path: String,
    position: [f32; 3],
    rotation: [f32; 4],
    center: [f32; 3],
    extents: [f32; 3],
}

#[derive(Clone, Debug)]
struct PickupWaypoint {
    path: String,
    closed: Affine,
    center: [f32; 3],
    extents: [f32; 3],
}

/// One animated transform of the clip that runs closed -> open.
#[derive(Clone, Debug, Deserialize)]
struct PanelCurve {
    /// Path from the locker's identity root, below the chamber.
    path: String,
    #[serde(default)]
    delta: [f32; 3],
    #[serde(default)]
    rotation: Option<[f32; 4]>,
    #[serde(default)]
    pivot: Option<[f32; 3]>,
    /// `BoxCollider.m_Center`, in the collider's own space.
    #[serde(default)]
    center: Option<[f32; 3]>,
}

impl LockerAnimations {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn chambers(&self, object: &str) -> Option<&[ChamberAnimation]> {
        self.prefabs
            .iter()
            .find(|prefab| prefab.object == object)
            .map(|prefab| prefab.chambers.as_slice())
    }
}

/// The first collision group of a locker's flap. A locker has no net id when the collision world
/// is built (the distributor spawns its structure afterwards), while net ids, door groups and
/// `wall_panel_group`s all stay far below this value.
const LOCKER_GROUP_BASE: u32 = 0x8000_0000;

/// The first placement id of a structure (room lockers are identified by the room key and their
/// path inside it, so only structures need a numeric placement). Two pedestals of the same prefab
/// are different placements and must not share a collision group.
pub const STRUCTURE_PLACEMENT_BASE: usize = 1 << 20;

/// One animated collider group of the map: the prefab it belongs to, which placement of it this
/// panel is on (a room instance or `STRUCTURE_PLACEMENT_BASE + structure index`; two copies of
/// one prefab are different placements), the panel path inside the prefab, the collision group
/// its colliders are registered under and their world-space motion.
#[derive(Clone, Debug)]
pub struct LockerPanel {
    pub key: String,
    pub placement: usize,
    pub path: String,
    pub group: u32,
    pub motion: PanelMotion,
    /// `BoxCollider.m_Center` shift of a collider at this path, in its own space.
    pub center: [f32; 3],
}

/// The animated flaps of every locker on the map, built once per round from `locker_anim.json`,
/// the facility and the distributor's structures.
#[derive(Default)]
pub struct LockerPanelSet {
    panels: Vec<LockerPanel>,
    /// Locker instance (`room:<room>/<path>#<index>` or `structure:<prefab>#<index>`) and chamber
    /// index -> `(group, open time, close time, panels)`. Keying by the instance, not just the
    /// prefab says, matters: a map can hold several copies of one locker prefab, each with its
    /// own flap.
    chambers: HashMap<(String, usize), ChamberAnimData>,
}

/// One animated chamber of a locker placement, as installed into `Lockers`.
struct ChamberAnimData {
    group: u32,
    open_time: f32,
    close_time: f32,
    panels: Vec<LockerPanel>,
    native: Option<NativeChamber>,
    pickup_waypoint: Option<PickupWaypoint>,
}

impl LockerPanelSet {
    /// Every panel of the map, for `Extras::locker_panels`.
    pub fn panels(&self) -> &[LockerPanel] {
        &self.panels
    }

    /// A chamber's animation, when the extractor found one for its prefab.
    fn chamber(&self, instance: &str, index: usize) -> Option<ChamberAnim> {
        let data = self.chambers.get(&(instance.to_owned(), index))?;
        Some(ChamberAnim {
            open_time: data.open_time,
            close_time: data.close_time,
            group: data.group,
            panels: data.panels.clone(),
            progress: 0.0,
            target: 0.0,
            native: data.native.clone(),
            pickup_waypoint: data.pickup_waypoint.clone(),
            playback: data
                .native
                .as_ref()
                .map(|_| crate::door_curves::Playback::settled(false)),
        })
    }

    /// The instance key of a room locker inside its room copy (the same string `Distribution`
    /// registers it under); `room_index` is the room's index in `Facility::rooms`, since one
    /// room prefab can be spawned twice.
    pub fn room_instance(room: &str, path: &str, room_index: usize) -> String {
        format!("room:{room}/{path}#{room_index}")
    }

    /// The instance key of a spawned structure's locker.
    pub fn structure_instance(prefab: &str, index: usize) -> String {
        format!("structure:{prefab}#{index}")
    }

    /// Builds the map's animated chambers: the room lockers from the facility's placements, then
    /// the distributor's structures (whose colliders live under `structure:<prefab>`).
    pub fn build(
        mapgen: &MapGenData,
        facility: &Facility,
        structures: &[SpawnedStructure],
        animations: &LockerAnimations,
    ) -> Self {
        let mut set = Self::default();
        let mut next_group = LOCKER_GROUP_BASE;
        for (room_index, room) in facility.rooms.iter().enumerate() {
            let data = mapgen.room(&room.room);
            for locker in &data.lockers {
                if !locker.active {
                    continue;
                }
                let Some(object) = locker.path.rsplit('/').next() else {
                    continue;
                };
                let position = add(room.position, rotate(room.rotation, locker.local_position));
                let rotation = multiply(room.rotation, locker.local_rotation);
                set.add_locker(
                    &format!("room:{}", room.room),
                    room_index,
                    &Self::room_instance(&room.room, &locker.path, room_index),
                    &locker.path,
                    object,
                    &locker.locker,
                    position,
                    rotation,
                    animations,
                    &mut next_group,
                );
            }
        }
        for (index, structure) in structures.iter().enumerate() {
            let Some(template) = mapgen.structures.templates.get(structure.template) else {
                continue;
            };
            let Some(locker) = &template.locker else {
                continue;
            };
            set.add_locker(
                &format!("structure:{}", structure.prefab),
                STRUCTURE_PLACEMENT_BASE + index,
                &Self::structure_instance(&structure.prefab, index),
                &structure.prefab,
                &structure.prefab,
                locker,
                structure.position,
                structure.rotation,
                animations,
                &mut next_group,
            );
        }
        set
    }

    #[allow(clippy::too_many_arguments)]
    fn add_locker(
        &mut self,
        key: &str,
        placement: usize,
        instance: &str,
        locker_path: &str,
        object: &str,
        data: &LockerData,
        position: [f32; 3],
        rotation: [f32; 4],
        animations: &LockerAnimations,
        next_group: &mut u32,
    ) {
        let Some(found) = animations.chambers(object) else {
            return;
        };
        // The prefab-relative prefix the collision world's collider paths start with.
        let root = match locker_path.rsplit_once('/') {
            Some((parent, _)) => format!("{parent}/{object}/"),
            None => format!("{object}/"),
        };
        for (index, chamber) in data.chambers.iter().enumerate() {
            // `chamber.path` runs from the room/prefab root; the clip's chamber path runs from
            // the locker root (`Chamber/Medkit Chamber`, `Pedestal`, ...).
            let relative = chamber
                .path
                .strip_prefix(locker_path)
                .map(|rest| rest.trim_start_matches('/'))
                .unwrap_or(chamber.path.as_str());
            let Some(animation) = found.iter().find(|a| a.path == relative) else {
                continue;
            };
            let mut panels = Vec::new();
            for panel in &animation.panels {
                let motion = PanelMotion {
                    delta: rotate(rotation, panel.delta),
                    base: [0.0; 3],
                    rotation: panel
                        .rotation
                        .map_or([0.0, 0.0, 0.0, 1.0], |q| q_rebased(q, rotation)),
                    pivot: add(position, rotate(rotation, panel.pivot.unwrap_or([0.0; 3]))),
                };
                panels.push(LockerPanel {
                    key: key.to_owned(),
                    placement,
                    path: format!("{root}{}", panel.path),
                    group: 0,
                    motion,
                    center: panel.center.unwrap_or([0.0; 3]),
                });
            }
            if panels.is_empty() {
                continue;
            }
            // The exact evaluator replaces the linear panel travel, so it cannot also apply a
            // `BoxCollider.m_Center` offset (the linear path does that separately).
            let native = animation
                .compiled_curves
                .as_ref()
                .filter(|_| animation.panels.iter().all(|panel| panel.center.is_none()))
                .and_then(|curves| {
                    let linear_paths: Vec<&str> = animation
                        .panels
                        .iter()
                        .map(|panel| panel.path.as_str())
                        .collect();
                    Some(NativeChamber {
                        curves: ChamberCurves::new(curves, &linear_paths)?,
                        root: Affine::from_pose(position, rotation),
                        prefix: root.clone(),
                    })
                });
            let group = *next_group;
            *next_group += 1;
            for panel in &mut panels {
                panel.group = group;
                self.panels.push(panel.clone());
            }
            self.chambers.insert(
                (instance.to_owned(), index),
                ChamberAnimData {
                    group,
                    open_time: animation.open_time,
                    close_time: animation.close_time,
                    panels,
                    pickup_waypoint: animation.pickup_waypoint.as_ref().map(|w| PickupWaypoint {
                        path: format!("{root}{}", w.path),
                        closed: Affine::from_pose(position, rotation)
                            .then(&Affine::from_pose(w.position, w.rotation)),
                        center: w.center,
                        extents: w.extents,
                    }),
                    native,
                },
            );
        }
    }
}

/// Whether a collider at `collider_path` rides the panel at `panel_path`: the collider is the
/// panel or below it. Panel paths carry the room/instance prefix the collision world uses,
/// while template colliders are prefab-relative, so a multi-segment suffix of the panel path
/// may name the same hierarchy (`HCZ_049/.../RegularMedkitStructure/Cube.001` vs
/// `RegularMedkitStructure/Cube.001`). A bare node name (`Cube.001`) never matches: several
/// lockers in one room share such names, and only the known instance prefix may be stripped.
pub(crate) fn panel_matches_path(panel_path: &str, collider_path: &str) -> bool {
    if collider_path == panel_path
        || collider_path
            .strip_prefix(panel_path)
            .is_some_and(|rest| rest.starts_with('/'))
    {
        return true;
    }
    for (i, _) in panel_path.match_indices('/') {
        let suffix = &panel_path[i + 1..];
        if !suffix.contains('/')
            || !(suffix == collider_path
                || collider_path
                    .strip_prefix(suffix)
                    .is_some_and(|rest| rest.starts_with('/')))
        {
            continue;
        }
        return true;
    }
    false
}

/// The animated panels a collider at `path` rides, outermost first, plus the `m_Center` shift of
/// the collider itself. The innermost match names the collision group.
pub(crate) fn matching_motions<'a>(
    panels: &[&'a LockerPanel],
    path: &str,
) -> Option<(&'a LockerPanel, Vec<PanelMotion>, [f32; 3])> {
    let mut innermost: Option<&LockerPanel> = None;
    let mut motions: Vec<(usize, PanelMotion)> = Vec::new();
    let mut center = [0.0; 3];
    for panel in panels {
        let below = panel_matches_path(&panel.path, path);
        if !below {
            continue;
        }
        if !panel.motion.is_static() {
            motions.push((panel.path.len(), panel.motion));
        }
        if panel.center != [0.0; 3] {
            center = panel.center;
        }
        if innermost.is_none_or(|current| panel.path.len() > current.path.len()) {
            innermost = Some(panel);
        }
    }
    let innermost = innermost?;
    motions.sort_by_key(|(len, _)| *len);
    Some((
        innermost,
        motions.into_iter().map(|(_, motion)| motion).collect(),
        center,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sl_mapgen::{DotNetRandom, MapGenerator};

    #[test]
    fn panel_path_matching_strips_only_the_instance_prefix() {
        let panel =
            "HCZ_049/Spawnpoints/UpperLevel/RegularMedkitStructure/firstaidlocker (1)/Cube.001";
        // Full collision-world path and its descendants match exactly.
        assert!(panel_matches_path(panel, panel));
        assert!(panel_matches_path(panel, &format!("{panel}/Collider")));
        // The prefab-relative template path (instance prefix stripped) matches.
        assert!(panel_matches_path(
            panel,
            "RegularMedkitStructure/firstaidlocker (1)/Cube.001"
        ));
        assert!(panel_matches_path(
            panel,
            "RegularMedkitStructure/firstaidlocker (1)/Cube.001/Child"
        ));
        // A bare node name must not match another locker's panel.
        assert!(!panel_matches_path(panel, "Cube.001"));
        // The neighboring same-named medkit in the same room must not match.
        assert!(!panel_matches_path(
            panel,
            "RegularMedkitStructure (1)/firstaidlocker (1)/Cube.001"
        ));
        // A different prefab with the same inner hierarchy must not match.
        assert!(!panel_matches_path(
            panel,
            "OtherMedkitStructure/firstaidlocker (1)/Cube.001"
        ));
    }

    #[test]
    fn flap_publishes_changes_through_completion_and_world_rebuild() {
        let mut lockers = Lockers::default();
        lockers.lockers.insert(
            1,
            Locker {
                component: 0,
                opened_index: 0,
                toggleable: true,
                chambers: vec![Chamber {
                    permissions: 0,
                    has_door: true,
                    animation_time: 2.0,
                    open: true,
                    ever_opened: true,
                    busy_until: 0.0,
                    content: Vec::new(),
                    held_back: Vec::new(),
                    anim: Some(ChamberAnim {
                        open_time: 2.0,
                        close_time: 1.0,
                        group: 7,
                        panels: Vec::new(),
                        progress: 0.0,
                        target: 1.0,
                        native: None,
                        playback: None,
                        pickup_waypoint: None,
                    }),
                }],
                colliders: Vec::new(),
                denied_until: 0.0,
            },
        );
        lockers.moving_flaps.insert((1, 0));
        lockers.update(0.5);
        assert_eq!(
            lockers.take_physics_changes(),
            BTreeMap::from([(7, LockerPhysicsChange::Linear(0.25))])
        );
        lockers.update(0.5);
        lockers.update(1.0);
        assert_eq!(
            lockers.take_physics_changes(),
            BTreeMap::from([(7, LockerPhysicsChange::Linear(1.0))])
        );
        assert!(lockers.moving_flaps.is_empty());
        lockers.update(10.0);
        assert!(lockers.take_physics_changes().is_empty());
        lockers.refresh_physics();
        assert_eq!(
            lockers.take_physics_changes(),
            BTreeMap::from([(7, LockerPhysicsChange::Linear(1.0))])
        );
    }

    /// The extracted world data on this machine; the tests skip when it is absent.
    fn fixture() -> Option<(
        MapGenData,
        Facility,
        Vec<SpawnedStructure>,
        LockerAnimations,
    )> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            root.join("world/mapgen.json"),
            root.join("world/locker_anim.json"),
        ];
        if paths.iter().any(|p| !p.exists()) {
            assert!(
                std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref() != Ok("1"),
                "required locker fixtures missing: {paths:?}"
            );
            eprintln!("skipped: extracted data missing");
            return None;
        }
        let mapgen = MapGenData::load(&paths[0]).unwrap();
        let facility = MapGenerator::new(&mapgen).unwrap().generate(12345);
        let structures =
            sl_mapgen::distribute_structures(&mapgen, &facility, &mut DotNetRandom::new(7))
                .unwrap();
        let animations = LockerAnimations::load(&paths[1]).unwrap();
        Some((mapgen, facility, structures, animations))
    }

    /// Places one copy of a structure prefab into a fresh panel set and returns its instance key.
    fn place_structure(
        set: &mut LockerPanelSet,
        mapgen: &MapGenData,
        animations: &LockerAnimations,
        prefab: &str,
    ) -> String {
        let template = mapgen
            .structures
            .templates
            .iter()
            .find(|template| template.prefab == prefab)
            .unwrap_or_else(|| panic!("{prefab} is not a structure template"));
        let data = template
            .locker
            .as_ref()
            .unwrap_or_else(|| panic!("{prefab} has no locker data"));
        let instance = LockerPanelSet::structure_instance(prefab, 0);
        let mut group = LOCKER_GROUP_BASE;
        set.add_locker(
            &format!("structure:{prefab}"),
            STRUCTURE_PLACEMENT_BASE,
            &instance,
            prefab,
            prefab,
            data,
            [1000.0, 100.0, 1000.0],
            [0.0, 0.0, 0.0, 1.0],
            animations,
            &mut group,
        );
        instance
    }

    /// Streamed curves replace the linear travel only where the evaluator can reproduce the clip:
    /// the EWL chamber uses them, while a chamber whose collider carries a `m_Center` offset
    /// (the `MiscLocker` leaves) keeps the model that applies that offset.
    #[test]
    fn streamed_locker_curves_are_used_and_center_panels_fall_back() {
        let Some((mapgen, _facility, _structures, animations)) = fixture() else {
            return;
        };
        let mut set = LockerPanelSet::default();
        let instance =
            place_structure(&mut set, &mapgen, &animations, "Experimental Weapon Locker");
        let ewl = set.chamber(&instance, 0).expect("the EWL chamber");
        assert!(ewl.native.is_some(), "the EWL clip must evaluate natively");
        assert!(ewl.playback.is_some());
        let motions = ewl.native_motions().expect("closed native motions");
        assert_eq!(motions.len(), ewl.panels.len());
        for (path, motion) in &motions {
            assert!(
                path.starts_with("Experimental Weapon Locker/"),
                "{path} is not a collision-world path"
            );
            // A settled closed chamber leaves every collider at its authored pose. The `f32`
            // world translation is ~1000 m in this fixture, so allow its rounding.
            for (i, row) in motion.0.iter().enumerate() {
                for (j, value) in row.iter().enumerate() {
                    let identity = if i == j { 1.0 } else { 0.0 };
                    assert!(
                        (value - identity).abs() < 5e-4,
                        "{path}: closed motion entry {i},{j} is {value}"
                    );
                }
            }
        }

        let mut set = LockerPanelSet::default();
        let instance = place_structure(&mut set, &mapgen, &animations, "MiscLocker");
        let misc = set
            .chamber(&instance, 0)
            .expect("the MiscLocker DoorA chamber");
        assert!(
            misc.native.is_none(),
            "a m_Center panel must keep the linear model"
        );
        assert!(misc.playback.is_none());
        assert!(
            misc.panels.iter().any(|panel| panel.center != [0.0; 3]),
            "the fixture no longer exercises a m_Center panel"
        );
    }

    /// A clip can finish before its cross-fade does (the medkit and rifle-rack clips do). The
    /// pose still blends during the remaining fade, so `update` must publish it after `progress`
    /// has clamped at its end; publishing only when `progress` changes would freeze the last
    /// intermediate pose and snap at the end.
    #[test]
    fn a_native_cross_fade_keeps_publishing_after_the_clip_ends() {
        let Some((mapgen, _facility, _structures, animations)) = fixture() else {
            return;
        };
        let mut set = LockerPanelSet::default();
        let instance = place_structure(&mut set, &mapgen, &animations, "RegularMedkitStructure");
        let mut anim = set.chamber(&instance, 0).expect("the medkit chamber");
        assert!(
            anim.native.is_some(),
            "the medkit clip must evaluate natively"
        );
        anim.target = 1.0;
        anim.playback
            .as_mut()
            .expect("a native chamber has a playback")
            .begin(true);
        let group = anim.group;
        let mut lockers = Lockers::default();
        lockers.lockers.insert(
            1,
            Locker {
                component: 0,
                opened_index: 0,
                toggleable: true,
                chambers: vec![Chamber {
                    permissions: 0,
                    has_door: true,
                    animation_time: 5.0,
                    open: true,
                    ever_opened: true,
                    busy_until: 0.0,
                    content: Vec::new(),
                    held_back: Vec::new(),
                    anim: Some(anim),
                }],
                colliders: Vec::new(),
                denied_until: 0.0,
            },
        );
        lockers.moving_flaps.insert((1, 0));

        let mut blending_after_clip = 0;
        let mut settled = false;
        for _ in 0..240 {
            lockers.update(1.0 / 120.0);
            let change = lockers.take_physics_changes().remove(&group);
            let anim = lockers.lockers[&1].chambers[0]
                .anim
                .as_ref()
                .expect("the chamber animation");
            let playback = anim.playback.as_ref().expect("a native playback");
            if anim.progress == 1.0 && !playback.settled_at_target() {
                blending_after_clip += 1;
                assert!(
                    matches!(change, Some(LockerPhysicsChange::Native(_))),
                    "a blending cross-fade must still publish its pose"
                );
            }
            if playback.settled_at_target() {
                settled = true;
                break;
            }
        }
        assert!(
            blending_after_clip > 0,
            "the fixture clip no longer ends before its cross-fade"
        );
        assert!(settled, "the medkit chamber never settled");
    }

    /// Several lockers of one prefab can stand in one room (`HCZ_MicroHID_New` has two
    /// `RegularMedkitStructure`s, `HCZ_939` a `MiscLocker` and a medkit). Keying a chamber by
    /// `(prefab, room, chamber)` made the last registration win, so the first locker got the
    /// second one's flap. Each instance must keep its own chamber animation.
    #[test]
    fn room_lockers_keep_a_chamber_each() {
        let Some((mapgen, facility, structures, animations)) = fixture() else {
            return;
        };
        let set = LockerPanelSet::build(&mapgen, &facility, &structures, &animations);
        let mut found = None;
        for (room_index, room) in facility.rooms.iter().enumerate() {
            let mut animated = Vec::new();
            for locker in &mapgen.room(&room.room).lockers {
                if !locker.active {
                    continue;
                }
                let instance = LockerPanelSet::room_instance(&room.room, &locker.path, room_index);
                if let Some(anim) = set.chamber(&instance, 0) {
                    animated.push((locker.path.clone(), anim));
                }
            }
            if animated.len() >= 2 {
                found = Some(animated);
                break;
            }
        }
        let animated = found.expect("no room in the facility has two animated lockers");
        for (path, anim) in &animated {
            assert!(
                !anim.panels.is_empty(),
                "{path}: an animated chamber without panels"
            );
            for panel in &anim.panels {
                assert!(
                    panel.path.starts_with(&format!("{path}/")),
                    "{path}: {panel:?} belongs to another locker"
                );
            }
        }
        let groups: std::collections::HashSet<u32> =
            animated.iter().map(|(_, anim)| anim.group).collect();
        assert_eq!(
            groups.len(),
            animated.len(),
            "two lockers in one room share a collision group: {animated:?}"
        );
    }

    /// Two pedestals of the same prefab in two places are different placements; the extractor's
    /// prefab names alone cannot tell them apart. They must get different groups and their
    /// panels must sit at their own pivots.
    #[test]
    fn identical_structure_prefabs_get_independent_groups() {
        let Some((mapgen, facility, structures, animations)) = fixture() else {
            return;
        };
        let set = LockerPanelSet::build(&mapgen, &facility, &structures, &animations);
        let mut by_prefab: HashMap<&str, Vec<(usize, ChamberAnim)>> = HashMap::new();
        for (index, structure) in structures.iter().enumerate() {
            let instance = LockerPanelSet::structure_instance(&structure.prefab, index);
            if let Some(anim) = set.chamber(&instance, 0) {
                by_prefab
                    .entry(structure.prefab.as_str())
                    .or_default()
                    .push((index, anim));
            }
        }
        let (prefab, copies) = by_prefab
            .iter()
            .find(|(_, copies)| copies.len() >= 2)
            .expect("no structure prefab is placed twice on this seed");
        let (first, second) = (&copies[0].1, &copies[1].1);
        assert_ne!(
            first.group, second.group,
            "{prefab}: two placements share collision group {}",
            first.group
        );
        let pivot = |anim: &ChamberAnim| anim.panels[0].motion.pivot;
        assert_ne!(
            pivot(first),
            pivot(second),
            "{prefab}: both placements carry the first one's pivot"
        );
        assert_ne!(panels_centre(first), panels_centre(second));
    }

    fn panels_centre(anim: &ChamberAnim) -> [f32; 3] {
        let n = anim.panels.len() as f32;
        let mut sum = [0.0; 3];
        for panel in &anim.panels {
            let p = panel.motion.pivot;
            for k in 0..3 {
                sum[k] += p[k];
            }
        }
        sum.map(|v| v / n)
    }
}
