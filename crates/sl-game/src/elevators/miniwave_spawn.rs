//! ConditionalSpawnpointHandler selection and authored ElevatorRoleSpawnpoint grid.
use crate::geometry::Vec3;
use rand::Rng;
use rand::seq::SliceRandom;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ownership {
    pub faction: Option<i32>,
    pub started: f64,
    pub invalidated: bool,
    pub protected: bool,
    pub cleared: bool,
}

impl Ownership {
    pub fn start(&mut self, faction: i32, now: f64) {
        *self = Self {
            faction: Some(faction),
            started: now,
            ..Self::default()
        };
    }
    pub fn reset(&mut self) {
        // Keep StartTime as the stock sequence does.
        self.faction = None;
    }
    pub fn invalidate_for(&mut self, faction: i32) {
        if self.faction == Some(faction) {
            self.invalidated = true;
        }
    }

    /// The stock ElevatorSpawnSequenceHandler.Update selects exactly one branch.
    /// Action acknowledgement changes the internal flags only once the owner-side
    /// action has actually been committed.
    pub fn action(self, phase: super::Sequence, contains_living: bool) -> Option<LifecycleAction> {
        use super::Sequence::*;
        match (self.faction.is_some(), phase) {
            (true, DoorOpening) if !self.protected => Some(LifecycleAction::ProtectContained),
            (true, Ready) if !contains_living => Some(LifecycleAction::ReturnToStaging),
            (false, MovingAway) if !self.cleared => Some(LifecycleAction::ClearContained),
            _ => None,
        }
    }

    pub fn acknowledge(&mut self, action: LifecycleAction) {
        match action {
            LifecycleAction::ProtectContained => self.protected = true,
            LifecycleAction::ReturnToStaging => self.reset(),
            LifecycleAction::ClearContained => self.cleared = true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleAction {
    ProtectContained,
    ReturnToStaging,
    ClearContained,
}

/// A chamber owns one shuffled, cyclic grid shared by all admitted roles.
pub struct GridCursor {
    points: Vec<Vec3>,
    next: usize,
}

impl GridCursor {
    pub fn new(points: Vec<Vec3>) -> Option<Self> {
        (!points.is_empty()).then_some(Self { points, next: 0 })
    }

    pub fn next_world(&mut self, origin: Vec3, rotation: [f32; 4]) -> Vec3 {
        let local = self.points[self.next];
        self.next = (self.next + 1) % self.points.len();
        crate::geometry::add(origin, crate::geometry::rotate(rotation, local))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub group: i32,
    pub ownership: Ownership,
    pub ready: bool,
    pub room: Option<usize>,
    pub position: Vec3,
}

#[derive(Clone, Copy, Debug)]
pub struct Occupant {
    pub faction: i32,
    pub room: Option<usize>,
    pub position: Vec3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub group: i32,
    pub force_reset: bool,
}

fn priority(candidate: Candidate, faction: i32, other_players: &[Occupant]) -> f32 {
    let owner = candidate.ownership;
    if owner.faction.is_some() && !owner.invalidated {
        return if owner.faction == Some(faction) {
            f32::MAX
        } else {
            f32::MIN
        };
    }
    if owner.faction.is_some() || !candidate.ready {
        return f32::MIN;
    }
    let mut distance = 0.0;
    let mut count = 0;
    for player in other_players
        .iter()
        .filter(|player| player.faction != faction && player.room.is_some() && player.room == candidate.room)
    {
        distance += crate::geometry::sqr_distance(player.position, candidate.position).sqrt();
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        distance / count as f32
    }
}

/// The caller must commit the selected sequence and any force-reset transaction
/// under the owner boundary. other_players excludes the player being assigned.
pub fn choose(
    candidates: &[Candidate],
    faction: i32,
    other_players: &[Occupant],
    rng: &mut impl Rng,
) -> Option<Selection> {
    let max = candidates
        .iter()
        .map(|c| priority(*c, faction, other_players))
        .reduce(f32::max)?;
    if max == f32::MIN {
        // Equal start times retain authored order, as in the stock foreach.
        let oldest = candidates.iter().reduce(|old, candidate| {
            if candidate.ownership.started < old.ownership.started {
                candidate
            } else {
                old
            }
        })?;
        return Some(Selection {
            group: oldest.group,
            force_reset: true,
        });
    }
    let ties: Vec<_> = candidates
        .iter()
        .filter(|c| priority(**c, faction, other_players) == max)
        .collect();
    Some(Selection {
        group: ties.choose(rng)?.group,
        force_reset: false,
    })
}

/// Local points in the scaled RelativeBounds, shared across roles per chamber.
pub fn grid(
    extents: Vec3,
    padding: f32,
    height_offset: f32,
    rng: &mut impl Rng,
) -> Option<Vec<Vec3>> {
    if !padding.is_finite()
        || padding <= 0.0
        || !height_offset.is_finite()
        || extents.iter().any(|v| !v.is_finite() || *v <= 0.0)
    {
        return None;
    }
    let lower = [-extents[0] + padding, -extents[1], -extents[2] + padding];
    let upper = [extents[0] - padding, extents[1], extents[2] - padding];
    let row_step = padding * 0.866;
    if !((upper[0] - lower[0]) / padding <= 512.0 && (upper[2] - lower[2]) / row_step <= 512.0) {
        return None;
    }
    let mut positions = Vec::new();
    let mut max = lower;
    let mut z = lower[2];
    let mut offset = 0.0;
    while z <= upper[2] {
        let mut x = lower[0] + offset;
        while x <= upper[0] {
            let position = [x, height_offset, z];
            positions.push(position);
            max[0] = max[0].max(x);
            max[2] = max[2].max(z);
            x += padding;
        }
        offset = padding * 0.5 - offset;
        z += row_step;
    }
    let shift = [(upper[0] - max[0]) * 0.5, 0.0, (upper[2] - max[2]) * 0.5];
    for p in &mut positions {
        *p = crate::geometry::add(*p, shift);
    }
    positions.shuffle(rng);
    (!positions.is_empty()).then_some(positions)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_faction_reuses_chamber_then_oldest_stale_chamber_resets() {
        let mut rng = rand::thread_rng();
        let mut candidates = [
            Candidate {
                group: 10,
                ownership: Default::default(),
                ready: true,
                room: Some(0),
                position: [0.0; 3],
            },
            Candidate {
                group: 11,
                ownership: Default::default(),
                ready: true,
                room: Some(0),
                position: [10.0, 0.0, 0.0],
            },
        ];
        let enemy = Occupant {
            room: Some(0),
            faction: 2,
            position: [1.0, 0.0, 0.0],
        };
        assert_eq!(
            choose(&candidates, 1, &[enemy], &mut rng).unwrap().group,
            11
        );
        candidates[0].ownership.start(1, 2.0);
        candidates[0].ready = false;
        assert_eq!(
            choose(&candidates, 1, &[enemy], &mut rng).unwrap().group,
            10
        );
        candidates[0].ownership.invalidate_for(1);
        candidates[1].ownership.start(2, 3.0);
        assert_eq!(
            choose(&candidates, 1, &[enemy], &mut rng),
            Some(Selection {
                group: 10,
                force_reset: true
            })
        );
        candidates[0].ownership.reset();
        assert_eq!(candidates[0].ownership.started, 2.0);
    }
    #[test]
    fn absent_door_room_has_zero_priority_without_matching_roomless_players() {
        let roomless = Candidate {
            group: 14,
            ownership: Default::default(),
            ready: true,
            room: None,
            position: [0.0; 3],
        };
        let enemy = Occupant {
            room: None,
            faction: 2,
            position: [10.0, 0.0, 0.0],
        };
        assert_eq!(priority(roomless, 1, &[enemy]), 0.0);
        assert!(!choose(&[roomless], 1, &[enemy], &mut rand::thread_rng()).unwrap().force_reset);
    }

    #[test]
    fn lifecycle_requires_acknowledged_owner_actions_and_resets_only_when_empty() {
        use super::super::Sequence::*;
        let mut state = Ownership::default();
        state.start(1, 5.0);
        assert_eq!(state.action(MovingAway, true), None);
        let protect = state.action(DoorOpening, true).unwrap();
        assert_eq!(protect, LifecycleAction::ProtectContained);
        assert_eq!(state.action(DoorOpening, true), Some(protect));
        state.acknowledge(protect);
        assert_eq!(state.action(DoorOpening, true), None);
        assert_eq!(state.action(Ready, true), None);
        let reset = state.action(Ready, false).unwrap();
        assert_eq!(reset, LifecycleAction::ReturnToStaging);
        state.acknowledge(reset);
        assert_eq!(state.faction, None);
        assert_eq!(state.started, 5.0);
        let clear = state.action(MovingAway, true).unwrap();
        assert_eq!(clear, LifecycleAction::ClearContained);
        state.acknowledge(clear);
        assert_eq!(state.action(MovingAway, true), None);
    }

    #[test]
    fn shared_grid_cursor_cycles_and_applies_current_bounds_transform() {
        let mut cursor = GridCursor::new(vec![[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0]]).unwrap();
        let identity = [0.0, 0.0, 0.0, 1.0];
        let yaw180 = [0.0, 1.0, 0.0, 0.0];
        assert_eq!(
            cursor.next_world([10.0, 0.0, 0.0], identity),
            [11.0, 0.0, 0.0]
        );
        assert_eq!(
            cursor.next_world([20.0, 0.0, 0.0], yaw180),
            [21.0, 0.0, 0.0]
        );
        assert_eq!(
            cursor.next_world([10.0, 0.0, 0.0], identity),
            [11.0, 0.0, 0.0]
        );
    }

    #[test]
    fn grid_uses_hex_spacing_and_centers_the_actual_rows() {
        let mut rng = rand::thread_rng();
        let grid = grid([1.5, 1.0, 1.5], 0.5, 0.2, &mut rng).unwrap();
        assert!(grid.len() > 5);
        assert!(
            grid.iter()
                .all(|p| p[0].abs() <= 1.0 && p[2].abs() <= 1.0 && p[1] == 0.2)
        );
        let min = grid.iter().map(|p| p[2]).reduce(f32::min).unwrap();
        let max = grid.iter().map(|p| p[2]).reduce(f32::max).unwrap();
        assert!((min + max).abs() < 0.0001);
    }
}
