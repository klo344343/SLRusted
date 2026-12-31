//! PB1 teammate contours and the ordinary Corroding/CardiacArrest status contours.
//!
//! ServerRoleSetFinalize distributes OutlineAdd after the client creates its role model.
//! The client owns the distance fade, POV selection and model teardown; a Distance modifier
//! has no synchronized editable values. Admin outlines use the nonspecialized wire effect.

use std::collections::{BTreeMap, HashMap, HashSet};

use mirror_proto::{NetworkWriter, message_id, pack, stable_hash};
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::Session;
use crate::effects::Effect;
use crate::players::Players;
use crate::roles::{role, team};

const ADD: &str = "Effects.Outlines.OutlineAddMessage";
const REMOVE: &str = "Effects.Outlines.OutlineRemoveMessage";
const TEAM_EFFECT: &str = "Effects.Outlines.TeamBasedOutlineEffect";
const ROLE_EFFECT: &str = "Effects.Outlines.RoleBasedOutlineEffect";
const DISTANCE_MODIFIER: &str = "Effects.Outlines.OutlineModifiers.DistanceBasedOutlineModifier";

#[derive(Clone, Copy)]
pub(crate) struct AdminOutline {
    pub priority: i32,
    pub color: [f32; 4],
    pub thickness: f32,
    pub shrink: f32,
    pub see_through_walls: bool,
    pub fill: bool,
}

#[derive(Clone, Copy)]
struct Profile {
    admin: Option<AdminOutline>,
    only_role: Option<i8>,
    priority: i32,
    see_through_walls: bool,
    team: u8,
    excluded: Option<i8>,
    color: [f32; 4],
    // The modifier sends SeeDistance before FadeStart (not in asset field order).
    distance: [f32; 4],
}

impl Profile {
    // PB1's Scp953 role field and the classic SCP model prefabs have the same values.
    const SCP: Self = Self {
        admin: None,
        only_role: None,
        priority: 100,
        see_through_walls: true,
        team: team::SCPS,
        excluded: None,
        color: [1.0; 4],
        distance: [5.0, 5.0, 75.0, 15.0],
    };

    // Dedicated PB1 Corroding component: role-limited and occluded by walls.
    const CORRODING: Self = Self {
        only_role: Some(role::SCP_106),
        priority: 0,
        see_through_walls: false,
        color: [
            f32::from_bits(0x3ea9_cb28),
            f32::from_bits(0x3e60_3d3e),
            f32::from_bits(0x3eb2_b78c),
            1.0,
        ],
        distance: [0.5, 1.0, 25.0, 10.0],
        ..Self::SCP
    };

    // Dedicated PB1 CardiacArrest component, also role-limited and occluded.
    const CARDIAC_ARREST: Self = Self {
        only_role: Some(role::SCP_049),
        color: [
            f32::from_bits(0x3eaa_aaab),
            f32::from_bits(0x3e60_e0e1),
            f32::from_bits(0x3eb2_b2b3),
            1.0,
        ],
        ..Self::CORRODING
    };

    fn for_role(role: i8) -> Option<Self> {
        // PB1 TeammateOutlineSubcontroller on the base role's CharacterModel prefab.
        // SCP-953 applies its own role field when it installs a disguise model.
        match role {
            role::SCP_173
            | role::SCP_106
            | role::SCP_049
            | role::SCP_096
            | role::SCP_049_2
            | role::SCP_939
            | role::SCP_3114 => Some(Self::SCP),
            role::FLAMINGO | role::ALPHA_FLAMINGO => Some(Self {
                team: team::FLAMINGOS,
                excluded: Some(role::SCP_079),
                color: [1.0, 0.0, f32::from_bits(0x3f54_6480), 1.0],
                distance: [0.5, 2.0, 60.0, 40.0],
                ..Self::SCP
            }),
            role::ZOMBIE_FLAMINGO => Some(Self {
                excluded: Some(role::SCP_079),
                distance: [1.0, 3.0, 75.0, 0.0],
                ..Self::SCP
            }),
            _ => None,
        }
    }

    fn can_send(self, recipient_role: i8, recipient_team: i32) -> bool {
        // OutlineEffect.CanBeSentTo: real SpectatorRole subclasses receive the effect so
        // their client can evaluate the selected POV later, independent of the current POV.
        self.admin.is_some()
            || matches!(recipient_role, role::SPECTATOR | role::OVERWATCH)
            || self.only_role.map_or_else(
                || recipient_team == i32::from(self.team) && self.excluded != Some(recipient_role),
                |role| role == recipient_role,
            )
    }
}

#[derive(Clone, Copy)]
struct Active {
    net_id: u32,
    id: i32,
    profile: Profile,
}

impl Active {
    fn packed(self) -> Vec<u8> {
        let p = self.profile;
        let mut w = NetworkWriter::new();
        let kind = if p.admin.is_some() {
            "Effects.Outlines.OutlineEffect"
        } else if p.only_role.is_some() {
            ROLE_EFFECT
        } else {
            TEAM_EFFECT
        };
        w.write_i32(stable_hash(kind))
            .write_i32(self.id)
            .write_u32(self.net_id)
            .write_i32(p.priority);
        for channel in p.color {
            w.write_f32(channel);
        }
        if let Some(admin) = p.admin {
            w.write_f32(admin.thickness)
                .write_f32(admin.shrink)
                .write_bool(admin.see_through_walls)
                .write_bool(admin.fill)
                .write_i32(0);
            return pack(message_id(ADD), w.as_bytes());
        }
        w.write_f32(10.0)
            .write_f32(0.0)
            .write_bool(p.see_through_walls)
            .write_bool(false)
            .write_i32(1)
            .write_i32(stable_hash(DISTANCE_MODIFIER));
        for distance in p.distance {
            w.write_f32(distance);
        }
        if let Some(role) = p.only_role {
            w.write_i32(1).write_i8(role);
        } else {
            w.write_u8(p.team)
                .write_i32(i32::from(p.excluded.is_some()));
            if let Some(role) = p.excluded {
                w.write_i8(role);
            }
        }
        pack(message_id(ADD), w.as_bytes())
    }

    fn remove_packed(self) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u32(self.net_id).write_i32(self.id);
        pack(message_id(REMOVE), w.as_bytes())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusContour {
    Corroding = 0,
    CardiacArrest = 1,
}

impl StatusContour {
    fn from_effect(effect: Effect) -> Option<Self> {
        match effect {
            Effect::Corroding => Some(Self::Corroding),
            Effect::CardiacArrest => Some(Self::CardiacArrest),
            _ => None,
        }
    }

    fn effect(self) -> Effect {
        match self {
            Self::Corroding => Effect::Corroding,
            Self::CardiacArrest => Effect::CardiacArrest,
        }
    }

    fn profile(self) -> Profile {
        match self {
            Self::Corroding => Profile::CORRODING,
            Self::CardiacArrest => Profile::CARDIAC_ARREST,
        }
    }
}

#[derive(Default)]
struct StatusContours {
    live: [Option<Active>; 2],
    // PB1 broadcasts every Add and Remove. A role-finalize replay instead
    // enumerates the controller's SortedSet, keyed solely by priority.
    // These profiles have equal priority: retain only the first entry for replay.
    replay: Option<StatusContour>,
}

pub(super) struct Outlines {
    enabled: bool,
    status_enabled: bool,
    next_id: i32,
    current: HashMap<ConnectionId, Active>,
    admin: HashMap<ConnectionId, BTreeMap<i32, Active>>,
    status: HashMap<ConnectionId, StatusContours>,
    pending_status: BTreeMap<ConnectionId, [Option<StatusContour>; 2]>,
    ready_clients: HashSet<ConnectionId>,
}

impl Outlines {
    pub(super) fn new(schema: &sl_proto::Schema) -> Self {
        // Older schemas and synthetic fixtures do not receive unknown messages.
        let has = |name| {
            schema
                .messages
                .iter()
                .any(|m| m.name == name && m.id == message_id(name))
        };
        let enabled = schema.game_version.as_deref() == Some("15.0.0") && has(ADD);
        Self {
            enabled,
            status_enabled: enabled && has(REMOVE),
            next_id: 0,
            current: HashMap::new(),
            admin: HashMap::new(),
            status: HashMap::new(),
            pending_status: BTreeMap::new(),
            ready_clients: HashSet::new(),
        }
    }

    pub(super) fn on_ready(&mut self, conn: ConnectionId) {
        if self.enabled && conn > HOST_CONNECTION {
            self.ready_clients.insert(conn);
        }
    }

    pub(super) fn forget(&mut self, conn: ConnectionId) {
        self.ready_clients.remove(&conn);
        self.retire_model(conn);
    }

    pub(super) fn retire_model(&mut self, conn: ConnectionId) {
        // Returning a CharacterModel destroys its outline controller without Remove.
        self.current.remove(&conn);
        self.admin.remove(&conn);
        self.status.remove(&conn);
        self.pending_status.remove(&conn);
    }

    pub(super) fn note_status(&mut self, conn: ConnectionId, effect: Effect) {
        if self.status_enabled
            && conn != HOST_CONNECTION
            && let Some(kind) = StatusContour::from_effect(effect)
        {
            // Coalesce same-frame intensity changes without reordering two
            // different status transitions on this target model.
            let pending = self.pending_status.entry(conn).or_default();
            if !pending.contains(&Some(kind))
                && let Some(slot) = pending.iter_mut().find(|slot| slot.is_none())
            {
                *slot = Some(kind);
            }
        }
    }

    fn replace(&mut self, conn: ConnectionId, net_id: u32, role: i8) {
        self.retire_model(conn);
        if let Some(profile) = Profile::for_role(role) {
            self.add(conn, net_id, profile);
        }
    }

    fn add(&mut self, conn: ConnectionId, net_id: u32, profile: Profile) {
        if self.enabled
            && conn != HOST_CONNECTION
            && let Some(visual) = self.allocate(net_id, profile)
        {
            self.current.insert(conn, visual);
        }
    }

    fn allocate(&mut self, net_id: u32, profile: Profile) -> Option<Active> {
        let id = self.next_id;
        self.next_id = id.checked_add(1)?;
        Some(Active {
            net_id,
            id,
            profile,
        })
    }

    fn set_status_contour(
        &mut self,
        owner: ConnectionId,
        net_id: u32,
        kind: StatusContour,
        enabled: bool,
    ) -> Option<(Active, Vec<u8>)> {
        let index = kind as usize;
        if enabled {
            if !self.status_enabled
                || self
                    .status
                    .get(&owner)
                    .is_some_and(|s| s.live[index].is_some())
            {
                return None;
            }
            let visual = self.allocate(net_id, kind.profile())?;
            let contours = self.status.entry(owner).or_default();
            contours.live[index] = Some(visual);
            contours.replay.get_or_insert(kind);
            Some((visual, visual.packed()))
        } else {
            let contours = self.status.get_mut(&owner)?;
            let visual = contours.live[index].take()?;
            // TryRemoveOutline removes by priority in the SortedSet. Still send
            // the requested effect ID, not the equal-priority replay slot's ID.
            contours.replay = None;
            if contours.live.iter().all(Option::is_none) {
                self.status.remove(&owner);
            }
            Some((visual, visual.remove_packed()))
        }
    }

    fn apply_953_model(&mut self, conn: ConnectionId, net_id: u32) {
        // Scp953DisguiseBase.OnModelApplied reuses the role instance's outline object
        // on the next controller. Reuse its ID across disguises, not across role lives.
        if self
            .current
            .get(&conn)
            .is_none_or(|active| active.net_id != net_id)
        {
            self.add(conn, net_id, Profile::SCP);
        }
    }

    fn can_address(
        &self,
        target: ConnectionId,
        visual: Active,
        receiver: ConnectionId,
        audience: (i8, i32),
        world: &World,
        server: &MirrorServer,
    ) -> bool {
        target != receiver
            && self.ready_clients.contains(&receiver)
            && server.is_ready(receiver)
            && visual.profile.can_send(audience.0, audience.1)
            && world
                .get(visual.net_id)
                .is_some_and(|obj| obj.observers().any(|observer| observer == receiver))
    }
}

impl Session {
    pub(crate) fn admin_add_outline(
        &mut self,
        owner: ConnectionId,
        net_id: u32,
        outline: AdminOutline,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<i32> {
        let outlines = &mut self.teammate_outlines;
        if !outlines.status_enabled || !self.fpc.contains_key(&owner) || world.get(net_id).is_none()
        {
            return None;
        }
        let priority = outline.priority;
        if outlines
            .current
            .get(&owner)
            .is_some_and(|active| active.profile.priority == priority)
            || outlines.status.get(&owner).is_some_and(|status| {
                status
                    .live
                    .iter()
                    .flatten()
                    .any(|active| active.profile.priority == priority)
            })
            || outlines
                .admin
                .get(&owner)
                .is_some_and(|current| current.contains_key(&priority))
        {
            return None;
        }
        let visual = outlines.allocate(
            net_id,
            Profile {
                priority,
                color: outline.color,
                admin: Some(outline),
                ..Profile::SCP
            },
        )?;
        outlines
            .admin
            .entry(owner)
            .or_default()
            .insert(priority, visual);
        self.broadcast_outline(owner, visual, &visual.packed(), world, server, now);
        Some(visual.id)
    }

    pub(crate) fn admin_remove_outline(
        &mut self,
        owner: ConnectionId,
        id: Option<i32>,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let outlines = &mut self.teammate_outlines;
        let mut removed = Vec::new();
        let matches = |visual: Active| id.is_none_or(|id| id == visual.id);
        if let Some(admin) = outlines.admin.get_mut(&owner) {
            admin.retain(|_, visual| {
                if matches(*visual) {
                    removed.push(*visual);
                    false
                } else {
                    true
                }
            });
            if admin.is_empty() {
                outlines.admin.remove(&owner);
            }
        }
        if outlines.current.get(&owner).copied().is_some_and(matches)
            && let Some(visual) = outlines.current.remove(&owner)
        {
            removed.push(visual);
        }
        if let Some(status) = outlines.status.get_mut(&owner) {
            for visual in &mut status.live {
                if visual.is_some_and(matches)
                    && let Some(visual) = visual.take()
                {
                    removed.push(visual);
                    status.replay = None;
                }
            }
            if status.live.iter().all(Option::is_none) {
                outlines.status.remove(&owner);
            }
        }
        for visual in &removed {
            self.broadcast_outline(owner, *visual, &visual.remove_packed(), world, server, now);
        }
        !removed.is_empty()
    }

    pub(super) fn finalize_teammate_outline(
        &mut self,
        owner: ConnectionId,
        net_id: u32,
        role: i8,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if role != role::SCP_953 {
            self.teammate_outlines.replace(owner, net_id, role);
            self.broadcast_teammate_outline(owner, world, server, now);
        }
        // The client's local role change clears its cached outlines. Recreate other
        // controllers' eligible visuals only after its new role is sent.
        if !self.pending_pack.contains(&owner) {
            self.send_teammate_outlines(owner, world, server, now);
        }
    }

    pub(super) fn apply_scp953_teammate_outline(
        &mut self,
        owner: ConnectionId,
        net_id: u32,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if self
            .role(owner)
            .is_some_and(|state| state.role == role::SCP_953)
        {
            self.teammate_outlines.apply_953_model(owner, net_id);
            self.broadcast_teammate_outline(owner, world, server, now);
        }
    }

    fn broadcast_teammate_outline(
        &self,
        owner: ConnectionId,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some(&visual) = self.teammate_outlines.current.get(&owner) {
            self.broadcast_outline(owner, visual, &visual.packed(), world, server, now);
        }
    }

    fn broadcast_outline(
        &self,
        owner: ConnectionId,
        visual: Active,
        packet: &[u8],
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        for &receiver in &self.order {
            // Initial RoleSyncInfoPack has not created the peers' models at this client.
            if !self.pending_pack.contains(&receiver)
                && self.teammate_outlines.can_address(
                    owner,
                    visual,
                    receiver,
                    self.outline_audience(receiver),
                    world,
                    server,
                )
            {
                server.send_packed(receiver, packet, RELIABLE, now);
            }
        }
    }

    pub(super) fn sync_status_outlines(
        &mut self,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        for (owner, pending) in std::mem::take(&mut self.teammate_outlines.pending_status) {
            let Some(handle) = players.get(owner) else {
                continue;
            };
            // Only ordinary FPC model lifetimes here. SCP-953 can replace its
            // model without a role change; don't synthesize a mark on that path.
            if !self.role(owner).is_some_and(|r| {
                r.is_alive() && crate::roles::is_fpc(r.role) && r.role != role::SCP_953
            }) {
                continue;
            }
            for kind in pending.into_iter().flatten() {
                let enabled = self
                    .effects
                    .active(owner, kind.effect(), self.simulation_now);
                if let Some((visual, packet)) =
                    self.teammate_outlines
                        .set_status_contour(owner, handle.net_id, kind, enabled)
                {
                    self.broadcast_outline(owner, visual, &packet, world, server, now);
                }
            }
        }
    }

    pub(super) fn send_teammate_outlines(
        &self,
        receiver: ConnectionId,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if !self.teammate_outlines.ready_clients.contains(&receiver) || !server.is_ready(receiver) {
            return;
        }
        let audience = self.outline_audience(receiver);
        for &target in &self.order {
            let teammate = self.teammate_outlines.current.get(&target);
            let status = self
                .teammate_outlines
                .status
                .get(&target)
                .and_then(|contours| {
                    let kind = contours.replay?;
                    contours.live[kind as usize].as_ref().filter(|_| {
                        self.effects
                            .active(target, kind.effect(), self.simulation_now)
                    })
                });
            let admin = self
                .teammate_outlines
                .admin
                .get(&target)
                .into_iter()
                .flat_map(|outlines| outlines.values());
            for &visual in teammate.into_iter().chain(status).chain(admin) {
                if self
                    .teammate_outlines
                    .can_address(target, visual, receiver, audience, world, server)
                {
                    server.send_packed(receiver, &visual.packed(), RELIABLE, now);
                }
            }
        }
    }

    /// `ReferenceHub.CanSeeAnyOutline` for an observer with a first person role.
    pub(super) fn sees_outline(&self, target: ConnectionId, role: i8, team: i32) -> bool {
        let outlines = &self.teammate_outlines;
        let status = outlines.status.get(&target);
        let admin = outlines.admin.get(&target);
        outlines
            .current
            .get(&target)
            .into_iter()
            .chain(status.into_iter().flat_map(|s| s.live.iter().flatten()))
            .chain(admin.into_iter().flat_map(|outlines| outlines.values()))
            .any(|visual| visual.profile.can_send(role, team))
    }

    fn outline_audience(&self, receiver: ConnectionId) -> (i8, i32) {
        (
            self.role(receiver).map_or(role::NONE, |r| r.role),
            self.team_of(receiver),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sl_net::ServerConfig;
    use sl_net::world::NetObject;

    fn schema(version: &str, add_id: u16) -> sl_proto::Schema {
        serde_json::from_value(serde_json::json!({
            "game_version": version, "messages": [{ "name": ADD, "id": add_id }],
            "behaviours": [], "writers": {}, "generated_writers": {}
        }))
        .unwrap()
    }

    #[test]
    fn pb1_scp_outline_matches_mirror_wire_fixture() {
        let wire = Active {
            net_id: 0x0102_0304,
            id: 3,
            profile: Profile::for_role(role::SCP_049).unwrap(),
        }
        .packed();
        // PB1 schema ID, signed stable type hashes, Color as four binary32 channels,
        // then the distances in the native write order (minimum, close, see, fade).
        assert_eq!(
            wire,
            [
                0xae, 0xa4, 0xd7, 0x91, 0x24, 0x29, 3, 0, 0, 0, 4, 3, 2, 1, 100, 0, 0, 0, 0, 0,
                128, 63, 0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 32, 65, 0, 0, 0, 0, 1,
                0, 1, 0, 0, 0, 0x75, 0x85, 0x32, 0xc9, 0, 0, 160, 64, 0, 0, 160, 64, 0, 0, 150, 66,
                0, 0, 112, 65, 0, 0, 0, 0, 0,
            ]
        );
    }

    #[test]
    fn pb1_corroding_add_and_remove_match_the_native_role_based_codec() {
        let contour = Active {
            net_id: 0x0102_0304,
            id: 4,
            profile: Profile::CORRODING,
        };
        assert_eq!(
            contour.packed(),
            [
                174, 164, 176, 219, 179, 32, 4, 0, 0, 0, 4, 3, 2, 1, 0, 0, 0, 0, 40, 203, 169, 62,
                62, 61, 96, 62, 140, 183, 178, 62, 0, 0, 128, 63, 0, 0, 32, 65, 0, 0, 0, 0, 0, 0,
                1, 0, 0, 0, 117, 133, 50, 201, 0, 0, 0, 63, 0, 0, 128, 63, 0, 0, 200, 65, 0, 0, 32,
                65, 1, 0, 0, 0, 3
            ]
        );
        assert_eq!(
            contour.remove_packed(),
            [0x5b, 0xc9, 4, 3, 2, 1, 4, 0, 0, 0]
        );
        assert!(
            contour
                .profile
                .can_send(role::SCP_106, i32::from(team::SCPS))
        );
        assert!(
            contour
                .profile
                .can_send(role::SPECTATOR, i32::from(team::DEAD))
        );
        assert!(
            !contour
                .profile
                .can_send(role::SCP_049, i32::from(team::SCPS))
        );
        assert!(
            !contour
                .profile
                .can_send(role::CLASS_D, i32::from(team::CLASS_D))
        );
    }

    #[test]
    fn pb1_cardiac_outline_has_exact_role_style_and_equal_priority_lifecycle() {
        let contour = Active {
            net_id: 0x0102_0304,
            id: 4,
            profile: Profile::CARDIAC_ARREST,
        };
        assert_eq!(
            contour.packed(),
            [
                174, 164, 176, 219, 179, 32, 4, 0, 0, 0, 4, 3, 2, 1, 0, 0, 0, 0, 171, 170, 170, 62,
                225, 224, 96, 62, 179, 178, 178, 62, 0, 0, 128, 63, 0, 0, 32, 65, 0, 0, 0, 0, 0, 0,
                1, 0, 0, 0, 117, 133, 50, 201, 0, 0, 0, 63, 0, 0, 128, 63, 0, 0, 200, 65, 0, 0, 32,
                65, 1, 0, 0, 0, 5
            ]
        );
        assert!(
            contour
                .profile
                .can_send(role::SCP_049, i32::from(team::SCPS))
        );
        assert!(
            contour
                .profile
                .can_send(role::SPECTATOR, i32::from(team::DEAD))
        );
        assert!(
            !contour
                .profile
                .can_send(role::SCP_106, i32::from(team::SCPS))
        );
        assert!(
            !contour
                .profile
                .can_send(role::CLASS_D, i32::from(team::CLASS_D))
        );

        let schema = serde_json::from_value(serde_json::json!({
            "game_version": "15.0.0",
            "messages": [{ "name": ADD, "id": 42158 }, { "name": REMOVE, "id": 51547 }],
            "behaviours": [], "writers": {}, "generated_writers": {}
        }))
        .unwrap();
        let mut outlines = Outlines::new(&schema);
        let (corroding, _) = outlines
            .set_status_contour(1, 42, StatusContour::Corroding, true)
            .unwrap();
        let (cardiac, _) = outlines
            .set_status_contour(1, 42, StatusContour::CardiacArrest, true)
            .unwrap();
        assert_ne!(corroding.id, cardiac.id);
        assert!(matches!(
            outlines.status[&1].replay,
            Some(StatusContour::Corroding)
        ));
        let (ended, remove) = outlines
            .set_status_contour(1, 42, StatusContour::CardiacArrest, false)
            .unwrap();
        assert_eq!(ended.id, cardiac.id);
        assert_eq!(remove, cardiac.remove_packed());
        // Equal priority removes the replay entry, not the other live effect's identity.
        assert!(outlines.status[&1].replay.is_none());
        assert_eq!(
            outlines.status[&1].live[StatusContour::Corroding as usize]
                .unwrap()
                .id,
            corroding.id
        );
    }

    #[test]
    fn pb1_flamingo_profiles_keep_different_teams_and_excluded_role() {
        let flock = Profile::for_role(role::FLAMINGO).unwrap();
        let zombie = Profile::for_role(role::ZOMBIE_FLAMINGO).unwrap();
        assert_eq!(flock.team, team::FLAMINGOS);
        assert_eq!(flock.color[2].to_bits(), 0x3f54_6480);
        assert_eq!(flock.distance, [0.5, 2.0, 60.0, 40.0]);
        assert_eq!(zombie.team, team::SCPS);
        assert!(!zombie.can_send(role::SCP_079, i32::from(team::SCPS)));
        assert!(zombie.can_send(role::SCP_096, i32::from(team::SCPS)));
        let packet = Active {
            net_id: 2,
            id: 0,
            profile: zombie,
        }
        .packed();
        assert_eq!(&packet[68..], &[0, 1, 0, 0, 0, 7]); // team, count, excluded role (079)
        for unsupported in [
            role::SCP_079,
            role::SCP_953,
            role::NTF_FLAMINGO,
            role::CHAOS_FLAMINGO,
            role::CLASS_D,
        ] {
            assert!(Profile::for_role(unsupported).is_none());
        }
    }

    #[test]
    fn pb1_outline_requires_ready_observation_and_permitted_audience() {
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut outlines = Outlines::new(&schema("15.0.0", 42158));
        let mut target_net_id = None;
        for conn in 1..=4 {
            server.on_connected(conn, 0.0);
            let spawned = world
                .add_player(&mut server, conn, NetObject::new(0, 1, vec![]), 0.0)
                .unwrap();
            if conn == 1 {
                target_net_id = Some(spawned);
            }
        }
        outlines.replace(1, target_net_id.unwrap(), role::SCP_173);
        let contour = outlines.current[&1];
        let scp = (role::SCP_049, i32::from(team::SCPS));
        let spectator = (role::SPECTATOR, i32::from(team::DEAD));
        let class_d = (role::CLASS_D, i32::from(team::CLASS_D));
        assert!(!outlines.can_address(1, contour, 2, scp, &world, &server));
        for conn in 1..=4 {
            outlines.on_ready(conn);
        }
        assert!(!outlines.can_address(1, contour, 1, scp, &world, &server));
        assert!(outlines.can_address(1, contour, 2, scp, &world, &server));
        assert!(outlines.can_address(1, contour, 3, spectator, &world, &server));
        assert!(!outlines.can_address(1, contour, 4, class_d, &world, &server));
        server.set_not_ready(2, 1.0);
        assert!(!outlines.can_address(1, contour, 2, scp, &world, &server));
        world.destroy(&mut server, contour.net_id, 1.0);
        assert!(!outlines.can_address(1, contour, 3, spectator, &world, &server));
    }

    #[test]
    fn pb1_scp953_outline_reuses_role_identity_only_across_its_disguise_models() {
        let mut outlines = Outlines::new(&schema("15.0.0", 42158));
        outlines.apply_953_model(1, 42);
        let exposed = outlines.current[&1];
        outlines.apply_953_model(1, 42);
        let disguised = outlines.current[&1];
        assert_eq!(disguised.id, exposed.id);
        assert!(
            disguised
                .profile
                .can_send(role::SCP_049, i32::from(team::SCPS))
        );
        assert!(
            !disguised
                .profile
                .can_send(role::CLASS_D, i32::from(team::CLASS_D))
        );
        outlines.retire_model(1);
        assert!(!outlines.current.contains_key(&1));
        outlines.apply_953_model(1, 42);
        assert_ne!(outlines.current[&1].id, exposed.id);
        outlines.forget(1);
        outlines.apply_953_model(1, 77);
        assert_eq!(outlines.current[&1].net_id, 77);
    }

    #[test]
    fn pb1_outline_retires_old_role_and_connection_instances() {
        let mut outlines = Outlines::new(&schema("15.0.0", 42158));
        outlines.on_ready(1);
        outlines.replace(1, 42, role::SCP_049);
        let old_id = outlines.current[&1].id;
        outlines.replace(1, 42, role::SCP_049);
        assert_ne!(outlines.current[&1].id, old_id);
        outlines.replace(1, 42, role::CLASS_D);
        assert!(!outlines.current.contains_key(&1));
        outlines.replace(1, 42, role::SCP_106);
        outlines.forget(1);
        assert!(!outlines.current.contains_key(&1));
        assert!(!outlines.ready_clients.contains(&1));
        outlines.replace(1, 77, role::SCP_173);
        assert_eq!(outlines.current[&1].net_id, 77);
        assert_ne!(outlines.current[&1].id, old_id);

        for unsupported in [schema("14.2.9", 42158), schema("15.0.0", 42159)] {
            let mut off = Outlines::new(&unsupported);
            off.on_ready(1);
            off.replace(1, 42, role::SCP_049);
            assert!(off.ready_clients.is_empty() && off.current.is_empty());
        }
    }

    #[test]
    fn pb1_outline_role_finalize_and_post_pack_use_reliable_targeted_delivery() {
        let role_data: Vec<crate::spawnpoints::HumanRoleData> =
            serde_json::from_value(serde_json::json!([
                {"role": role::SCP_049, "team": team::SCPS, "object": "049", "active": true},
                {"role": role::SCP_173, "team": team::SCPS, "object": "173", "active": true},
                {"role": role::CLASS_D, "team": team::CLASS_D, "object": "D", "active": true}
            ]))
            .unwrap();
        let mut game = Session::new(
            Default::default(),
            std::sync::Arc::new(schema("15.0.0", 42158)),
            crate::spawnpoints::RoleSpawnpoints::new(
                &role_data,
                &Default::default(),
                &mut rand::thread_rng(),
            ),
            Default::default(),
            None,
            10,
        );
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig::default());
        let target = 1;
        let mut net_id = 0;
        for (conn, role) in [
            (target, role::SCP_173),
            (2, role::SCP_049),
            (3, role::SPECTATOR),
            (4, role::CLASS_D),
        ] {
            server.on_connected(conn, 0.0);
            let spawned = world
                .add_player(&mut server, conn, NetObject::new(0, 1, vec![]), 0.0)
                .unwrap();
            game.on_player_added(conn);
            game.teammate_outlines.on_ready(conn);
            game.roles.get_mut(&conn).unwrap().role = role;
            if conn == target {
                net_id = spawned;
            }
        }
        let collect = |server: &mut MirrorServer, now| {
            server.flush(now);
            let mut receivers = Vec::new();
            while let Some(tx) = server.poll_transmit() {
                for packed in mirror_proto::unbatch(&tx.data).unwrap().1 {
                    let (id, payload) = mirror_proto::unpack(packed).unwrap();
                    if id == 42158 {
                        assert_eq!(tx.channel, RELIABLE);
                        assert_eq!(
                            u32::from_le_bytes(payload[8..12].try_into().unwrap()),
                            net_id
                        );
                        receivers.push(tx.conn);
                    }
                }
            }
            receivers.sort_unstable();
            receivers
        };
        // A live teammate got its initial pack already. The new spectator must wait
        // for its own pack even though its connection is ready and observes the source.
        game.pending_pack.retain(|&conn| conn == 3);
        game.finalize_teammate_outline(target, net_id, role::SCP_173, &world, &mut server, 1.0);
        assert_eq!(collect(&mut server, 1.0), vec![2]);
        game.pending_pack.clear();
        game.send_teammate_outlines(3, &world, &mut server, 2.0);
        assert_eq!(collect(&mut server, 2.0), vec![3]);
        // A ready living human observes the same source but is not an allowed
        // recipient. The role-finalize replay grants access when this same slot
        // becomes an SCP and stops targeting it when it returns to Class D.
        game.send_teammate_outlines(4, &world, &mut server, 2.1);
        assert!(collect(&mut server, 2.1).is_empty());
        game.roles.get_mut(&4).unwrap().role = role::SCP_049;
        game.send_teammate_outlines(4, &world, &mut server, 2.2);
        assert_eq!(collect(&mut server, 2.2), vec![4]);
        game.roles.get_mut(&4).unwrap().role = role::CLASS_D;
        game.send_teammate_outlines(4, &world, &mut server, 2.3);
        assert!(collect(&mut server, 2.3).is_empty());

        game.finalize_teammate_outline(target, net_id, role::CLASS_D, &world, &mut server, 3.0);
        game.send_teammate_outlines(3, &world, &mut server, 3.0);
        assert!(collect(&mut server, 3.0).is_empty());
    }
}

#[cfg(test)]
#[test]
fn admin_outline_serializes_without_role_or_distance_modifiers() {
    let style = AdminOutline {
        priority: 12,
        color: [0.0, 0.5, 1.0, 1.0],
        thickness: 4.0,
        shrink: 0.25,
        see_through_walls: false,
        fill: true,
    };
    let visual = Active {
        net_id: 10,
        id: 2,
        profile: Profile {
            admin: Some(style),
            priority: style.priority,
            color: style.color,
            ..Profile::SCP
        },
    };
    let packet = visual.packed();
    let mut reader = mirror_proto::NetworkReader::new(&packet[2..]);
    assert_eq!(
        reader.read_i32().unwrap(),
        stable_hash("Effects.Outlines.OutlineEffect")
    );
    assert_eq!(reader.read_i32().unwrap(), 2);
    assert_eq!(reader.read_u32().unwrap(), 10);
    assert_eq!(reader.read_i32().unwrap(), 12);
    for channel in style.color {
        assert_eq!(reader.read_f32().unwrap(), channel);
    }
    assert_eq!(reader.read_f32().unwrap(), 4.0);
    assert_eq!(reader.read_f32().unwrap(), 0.25);
    assert!(!reader.read_bool().unwrap());
    assert!(reader.read_bool().unwrap());
    assert_eq!(reader.read_i32().unwrap(), 0);
    assert_eq!(reader.remaining(), 0);
}
