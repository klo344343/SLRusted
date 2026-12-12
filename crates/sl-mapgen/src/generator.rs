//! Port of `SeedSynchronizer.GenerateFacility` and the zone generators.
//!
//! Floating point follows the original: weights and positions are `float` (f32) in C#, the
//! random roll is `double`. Order of operations is kept as written in the game, since f32
//! rounding depends on it.

use std::collections::HashMap;

use crate::DotNetRandom;
use crate::atlas::{Atlas, Interpretation, interpret};
use crate::connectors::{SpawnedConnector, spawn_connectors};
use crate::data::{
    AtlasGeneratorData, GeneratorData, Holiday, MapGenData, ROOM_NAME_HCZ_CHECKPOINT_TO_ENTRANCE,
    ROOM_SHAPE_STRAIGHT,
};
use crate::math::{add, qmul, rotate, sub};

/// `RoomIdentifier.GridScale` (x and z; y is the zone height).
const GRID_SCALE_XZ: f32 = 15.0;
/// `SpawnableRoom.MaxRegistrations`: cap on the instances a prefab reserves asset ids for.
const MAX_REGISTRATIONS: i32 = 12;

fn room_world_bounds(
    renderers: &[[[f32; 3]; 4]],
    position: [f32; 3],
    rotation: [f32; 4],
) -> Option<[[f32; 3]; 2]> {
    if renderers.is_empty() {
        return None;
    }
    let mut min = position;
    let mut max = position;
    for &[center, x, y, z] in renderers {
        let center = add(position, rotate(rotation, center));
        let axes = [x, y, z].map(|axis| rotate(rotation, axis));
        for i in 0..3 {
            let extent = axes.iter().map(|axis| axis[i].abs()).sum::<f32>();
            min[i] = min[i].min(center[i] - extent);
            max[i] = max[i].max(center[i] + extent);
        }
    }
    Some([min, max])
}

#[cfg(test)]
mod room_bounds_tests {
    use super::room_world_bounds;

    #[test]
    fn room_bounds_union_includes_the_origin_and_rotates_each_mesh_box() {
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let renderers = [
            [
                [4.0, 1.0, 0.0],
                [2.0, 0.0, 0.0],
                [0.0, 0.5, 0.0],
                [0.0, 0.0, 1.0],
            ],
            [
                [0.0, 0.0, 3.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
        ];
        let position = [10.0, 2.0, 20.0];
        let rotation = [0.0, half, 0.0, half];
        let [min, max] = room_world_bounds(&renderers, position, rotation).unwrap();
        for (actual, expected) in min.into_iter().zip([9.0, 1.0, 14.0]) {
            assert!((actual - expected).abs() < 1e-5);
        }
        for (actual, expected) in max.into_iter().zip([14.0, 3.5, 21.0]) {
            assert!((actual - expected).abs() < 1e-5);
        }
        let [min, _] = room_world_bounds(&renderers[..1], position, rotation).unwrap();
        assert_eq!(min[1], position[1], "the room origin is inside the union");
    }
}

/// A room placed by the generator.
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnedRoom {
    /// Key of the spawned prefab in `MapGenData::rooms` (after holiday substitution).
    pub room: String,
    pub prefab: String,
    pub name: i32,
    pub shape: i32,
    pub zone: i32,
    pub position: [f32; 3],
    /// World rotation as a quaternion (x, y, z, w).
    pub rotation: [f32; 4],
    /// `RoomIdentifier.WorldspaceBounds` as world minimum and maximum.
    pub world_bounds: Option<[[f32; 3]; 2]>,
    /// `SpawnableRoom.DuplicateId`: how many of this prefab were spawned before it in its zone.
    pub duplicate_id: i32,
    /// Grid coordinates within the zone atlas (`None` for single-room zones).
    pub coords: Option<[i32; 2]>,
    /// Networked objects inside the room, spawned by `SpawnableRoom.SetupNetIdHandlers`.
    pub identities: Vec<SpawnedIdentity>,
}

/// A `NetworkIdentity` inside a spawned room, with the asset id the client expects for it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnedIdentity {
    pub asset_id: u32,
    pub path: String,
    pub source_key: Option<String>,
    pub object: String,
    /// World position (f32 math differs slightly from Unity's matrix chain; allow ~1e-3).
    pub position: [f32; 3],
    /// World rotation (x, y, z, w).
    pub rotation: [f32; 4],
    /// Accumulated (lossy) scale relative to the room root. For `extracted` objects this is the
    /// spawn `localScale` (`StaticBaker` keeps their world pose under a scale-1 root).
    pub scale: [f32; 3],
    pub active_self: bool,
    /// Active in the room's hierarchy (Awake and Start have run).
    pub active: bool,
    /// Moved to the root by `StaticBaker`: the spawn message carries the world pose.
    pub extracted: bool,
}

/// Result of generating the facility for one seed.
#[derive(Clone, Debug, Default)]
pub struct Facility {
    pub seed: i32,
    pub rooms: Vec<SpawnedRoom>,
    /// Room connectors (doors, hallways, clutter) spawned between rooms by the server.
    pub connectors: Vec<SpawnedConnector>,
    /// Problems the original would log with `Debug.LogError` while continuing.
    pub warnings: Vec<String>,
}

/// Facility generator with the atlases decoded once.
pub struct MapGenerator<'a> {
    data: &'a MapGenData,
    /// Decoded atlases per generator (empty for single-room zones).
    atlases: Vec<Vec<Atlas>>,
    holiday: Holiday,
    /// First asset id of every registered room prefab (`SpawnableRoom.RegisterIdentities`).
    asset_id_bases: HashMap<String, u32>,
}

impl<'a> MapGenerator<'a> {
    pub fn new(data: &'a MapGenData) -> Result<Self, String> {
        let atlases = data
            .generators
            .iter()
            .map(|g| match atlas_data(g) {
                Some(a) => a.atlases.iter().map(Atlas::from_data).collect(),
                None => Ok(Vec::new()),
            })
            .collect::<Result<_, _>>()?;
        let mut generator = Self {
            data,
            atlases,
            holiday: Holiday::None,
            asset_id_bases: HashMap::new(),
        };
        generator.asset_id_bases = generator.register_identities();
        Ok(generator)
    }

    /// Overrides the active holiday (`GameCore.Version.ActiveHoliday`).
    pub fn with_holiday(mut self, holiday: Holiday) -> Self {
        self.holiday = holiday;
        self.asset_id_bases = self.register_identities();
        self
    }

    /// `SpawnableRoom.RegisterIdentities` as called by the zone generators, in order.
    ///
    /// Ids come from a process-wide counter starting at 1 and each prefab registers only once,
    /// so they depend on the generator data and the holiday but not on the seed. Every prefab
    /// reserves `clamp(MaxAmount, 1, 12)` blocks, one per possible instance.
    fn register_identities(&self) -> HashMap<String, u32> {
        let mut bases = HashMap::new();
        let mut next: u32 = 1;
        let mut register = |key: &str| {
            if bases.contains_key(key) {
                return;
            }
            let room = self.data.room(key);
            bases.insert(key.to_owned(), next);
            let blocks = room.max_amount.clamp(1, MAX_REGISTRATIONS) as u32;
            next = next.wrapping_add(blocks.wrapping_mul(room.identities.len() as u32));
        };
        for generator in &self.data.generators {
            match generator {
                GeneratorData::Single { room, .. } => register(self.resolve_variant(room)),
                other => {
                    for key in &atlas_data(other).expect("atlas generator").compatible_rooms {
                        register(self.resolve_variant(key));
                    }
                }
            }
        }
        bases
    }

    /// A spawned room with its networked children (`SetupNetIdHandlers(duplicate_id)`).
    fn spawned_room(
        &self,
        key: &str,
        position: [f32; 3],
        rotation: [f32; 4],
        duplicate_id: i32,
        coords: Option<[i32; 2]>,
    ) -> SpawnedRoom {
        let data = self.data.room(key);
        let count = data.identities.len() as u32;
        let base = self.asset_id_bases[key].wrapping_add(count.wrapping_mul(duplicate_id as u32));
        let identities = data
            .identities
            .iter()
            .enumerate()
            .map(|(i, identity)| SpawnedIdentity {
                asset_id: base.wrapping_add(i as u32),
                path: identity.path.clone(),
                source_key: identity.source_key.clone(),
                object: identity.object.clone(),
                position: add(position, rotate(rotation, identity.local_position)),
                rotation: qmul(rotation, identity.local_rotation),
                scale: identity.local_scale,
                active_self: identity.active_self,
                active: identity.active,
                extracted: identity.extracted,
            })
            .collect();
        SpawnedRoom {
            room: key.to_owned(),
            prefab: data.prefab.clone(),
            name: data.name,
            shape: data.shape,
            zone: data.zone,
            position,
            rotation,
            world_bounds: room_world_bounds(&data.renderer_bounds, position, rotation),
            duplicate_id,
            coords,
            identities,
        }
    }

    /// `SeedSynchronizer.GenerateFacility` with `new System.Random(seed)`.
    pub fn generate(&self, seed: i32) -> Facility {
        let mut rng = DotNetRandom::new(seed);
        let mut facility = Facility {
            seed,
            ..Facility::default()
        };
        // `Interpreted` of every atlas generator, as left after its run (EZ reads HCZ's).
        let mut interpreted: Vec<Option<Vec<Interpretation>>> =
            vec![None; self.data.generators.len()];

        for (index, generator) in self.data.generators.iter().enumerate() {
            let result = match generator {
                GeneratorData::Atlas(g) | GeneratorData::Lcz(g) => {
                    let zone = AtlasZone::new(self, g, index, [0.0; 3], 0.0);
                    zone.generate(&mut rng, &mut facility, &mut interpreted, None)
                }
                GeneratorData::Ez {
                    atlas,
                    hcz_generator,
                    hard_position_offset,
                    hard_rotation_offset,
                } => {
                    let zone = AtlasZone::new(
                        self,
                        atlas,
                        index,
                        *hard_position_offset,
                        *hard_rotation_offset,
                    );
                    zone.generate(
                        &mut rng,
                        &mut facility,
                        &mut interpreted,
                        Some(*hcz_generator),
                    )
                }
                GeneratorData::Single {
                    room,
                    position,
                    rotation,
                    ..
                } => {
                    let key = self.resolve_variant(room);
                    let rotation = if rotation.iter().all(|&c| c == 0.0) {
                        [0.0, 0.0, 0.0, 1.0]
                    } else {
                        *rotation
                    };
                    facility
                        .rooms
                        .push(self.spawned_room(key, *position, rotation, 0, None));
                    Ok(())
                }
            };
            if let Err(e) = result {
                // The original catches the exception per zone and carries on with the next one.
                facility
                    .warnings
                    .push(format!("generator #{index} failed: {e}"));
            }
        }
        facility.connectors = spawn_connectors(self.data, &facility.rooms, seed);
        facility
    }

    /// `HolidayVariants.TryGetResult`: the variant for the active holiday, if any.
    fn resolve_variant<'k>(&'k self, key: &'k str) -> &'k str {
        let holiday = self.holiday as i32;
        self.data
            .room(key)
            .holiday_variants
            .iter()
            .find(|v| v.holiday == holiday)
            .map_or(key, |v| v.room.as_str())
    }
}

fn atlas_data(g: &GeneratorData) -> Option<&AtlasGeneratorData> {
    match g {
        GeneratorData::Atlas(a) | GeneratorData::Lcz(a) => Some(a),
        GeneratorData::Ez { atlas, .. } => Some(atlas),
        GeneratorData::Single { .. } => None,
    }
}

/// `Quaternion.Euler(0, y, 0)`.
fn y_rotation(degrees: f32) -> [f32; 4] {
    let half = degrees.to_radians() * 0.5;
    [0.0, half.sin(), 0.0, half.cos()]
}

/// One run of `AtlasZoneGenerator.Generate` (and the EZ subclass).
struct AtlasZone<'g, 'a> {
    mapgen: &'g MapGenerator<'a>,
    data: &'g AtlasGeneratorData,
    index: usize,
    hard_position_offset: [f32; 3],
    hard_rotation_offset: f32,
    /// `EntranceZoneGenerator._positionOffset`; zero until computed.
    position_offset: [f32; 3],
    /// `Spawned`: interpretation and chosen candidate key.
    spawned: Vec<([i32; 2], &'g str)>,
}

impl<'g, 'a> AtlasZone<'g, 'a> {
    fn new(
        mapgen: &'g MapGenerator<'a>,
        data: &'g AtlasGeneratorData,
        index: usize,
        hard_position_offset: [f32; 3],
        hard_rotation_offset: f32,
    ) -> Self {
        Self {
            mapgen,
            data,
            index,
            hard_position_offset,
            hard_rotation_offset,
            position_offset: [0.0; 3],
            spawned: Vec::new(),
        }
    }

    fn generate(
        mut self,
        rng: &mut DotNetRandom,
        facility: &mut Facility,
        interpreted_by_generator: &mut [Option<Vec<Interpretation>>],
        hcz_generator: Option<usize>,
    ) -> Result<(), String> {
        let is_ez = hcz_generator.is_some();
        if let Some(hcz) = hcz_generator
            && interpreted_by_generator[hcz].is_none()
        {
            return Err("Entrance Zone requires HCZ to generate first".into());
        }

        let atlases = &self.mapgen.atlases[self.index];
        let atlas = &atlases[rng.next_max(atlases.len() as i32) as usize];
        let mut interpreted = interpret(atlas, &self.mapgen.data.pair_definitions, rng);

        // RandomizeInterpreted; EZ first aligns itself to the HCZ checkpoints.
        if let Some(hcz) = hcz_generator {
            let hcz_data =
                atlas_data(&self.mapgen.data.generators[hcz]).expect("HCZ is an atlas generator");
            let hcz_interpreted = interpreted_by_generator[hcz].as_deref().unwrap();
            let hcz_centroid = checkpoint_centroid(hcz_interpreted, |i| base_position(hcz_data, i));
            let own_centroid = checkpoint_centroid(&interpreted, |i| self.position(i, is_ez));
            interpreted_by_generator[self.index] = Some(interpreted.clone());
            let (hcz_centroid, own_centroid) = (hcz_centroid?, own_centroid?);
            self.position_offset = add(sub(hcz_centroid, own_centroid), self.hard_position_offset);
        }
        let mut n = interpreted.len() as i32;
        while n > 1 {
            n -= 1;
            let k = rng.next_max(n + 1);
            interpreted.swap(n as usize, k as usize);
        }
        interpreted_by_generator[self.index] = Some(interpreted.clone());

        for interpretation in &interpreted {
            if let Err(e) = self.process(interpretation, rng, facility, is_ez) {
                facility.warnings.push(e);
            }
        }
        Ok(())
    }

    /// `GetPositionAndRotation` (with the EZ override when `is_ez`).
    fn position(&self, i: &Interpretation, is_ez: bool) -> [f32; 3] {
        let p = base_position(self.data, i);
        if is_ez {
            add(p, self.position_offset)
        } else {
            p
        }
    }

    fn rotation_y(&self, i: &Interpretation, is_ez: bool) -> f32 {
        if is_ez {
            i.rotation_y + self.hard_rotation_offset
        } else {
            i.rotation_y
        }
    }

    fn previously_spawned(&self, candidate: &str) -> i32 {
        self.spawned.iter().filter(|(_, c)| *c == candidate).count() as i32
    }

    fn chance_weight(&self, coords: [i32; 2], candidate: &str) -> f32 {
        let room = self.mapgen.data.room(candidate);
        let [x, y] = coords;
        let neighbours = [[x, y + 1], [x, y - 1], [x - 1, y], [x + 1, y]];
        let mut weight = room.chance_multiplier;
        for (spawned_coords, chosen) in &self.spawned {
            if *chosen == candidate && neighbours.contains(spawned_coords) {
                weight *= room.adjacent_chance_multiplier;
            }
        }
        weight
    }

    /// `ProcessInterpreted`.
    fn process(
        &mut self,
        i: &Interpretation,
        rng: &mut DotNetRandom,
        facility: &mut Facility,
        is_ez: bool,
    ) -> Result<(), String> {
        let specific = !i.specific_rooms.is_empty();
        let mut candidates: Vec<&'g str> = Vec::new();
        let mut total: f32 = 0.0;
        for key in &self.data.compatible_rooms {
            let key = self.mapgen.resolve_variant(key);
            let room = self.mapgen.data.room(key);
            let count = self.previously_spawned(key);
            let eligible = specific == room.special_room
                && (!specific || i.specific_rooms.contains(&room.name))
                && room.shape == i.shape
                && count < room.max_amount;
            if !eligible {
                continue;
            }
            if count < room.min_amount {
                self.spawn(i, key, facility, is_ez);
                return Ok(());
            }
            total += self.chance_weight(i.coords, key);
            candidates.push(key);
        }
        if candidates.is_empty() || total == 0.0 {
            return Err(format!(
                "no candidates found for zone {} {:?}",
                self.data.target_zone, i
            ));
        }

        let roll = rng.next_double() * total as f64;
        let mut cumulative: f32 = 0.0;
        for key in candidates {
            cumulative += self.chance_weight(i.coords, key);
            if roll <= cumulative as f64 {
                self.spawn(i, key, facility, is_ez);
                return Ok(());
            }
        }
        Err(format!(
            "random room spawning failed for zone {} {:?}",
            self.data.target_zone, i
        ))
    }

    fn spawn(&mut self, i: &Interpretation, key: &'g str, facility: &mut Facility, is_ez: bool) {
        let duplicate_id = self.previously_spawned(key);
        facility.rooms.push(self.mapgen.spawned_room(
            key,
            self.position(i, is_ez),
            y_rotation(self.rotation_y(i, is_ez)),
            duplicate_id,
            Some(i.coords),
        ));
        self.spawned.push((i.coords, key));
    }
}

/// `AtlasZoneGenerator.GetPositionAndRotation` (base implementation).
fn base_position(data: &AtlasGeneratorData, i: &Interpretation) -> [f32; 3] {
    [
        i.coords[0] as f32 * GRID_SCALE_XZ,
        data.zone_height,
        i.coords[1] as f32 * GRID_SCALE_XZ,
    ]
}

/// `EntranceZoneGenerator.FindCheckpointPositions`.
fn checkpoint_centroid(
    interpreted: &[Interpretation],
    position: impl Fn(&Interpretation) -> [f32; 3],
) -> Result<[f32; 3], String> {
    let points: Vec<[f32; 3]> = interpreted
        .iter()
        .filter(|i| {
            i.shape == ROOM_SHAPE_STRAIGHT
                && i.specific_rooms
                    .contains(&ROOM_NAME_HCZ_CHECKPOINT_TO_ENTRANCE)
        })
        .map(position)
        .collect();
    match points.as_slice() {
        [a, b] => {
            let sum = add(*a, *b);
            Ok([sum[0] / 2.0, sum[1] / 2.0, sum[2] / 2.0])
        }
        _ => Err(format!(
            "HCZ-EZ require two checkpoints, found {}",
            points.len()
        )),
    }
}
