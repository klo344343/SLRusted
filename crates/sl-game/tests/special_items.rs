//! SCP-330 and SCP-244 with the extracted item, pickup, player, and bowl templates.

use std::{path::Path, sync::Arc};

use mirror_proto::{NetworkWriter, function_hash, message_id};
use sl_game::doors::Doors;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::objects::instantiate;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp330::{self, Candy, MAX_CANDIES};
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

struct Setup {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    bowl: u32,
    pickup_asset_id: u32,
    jar: sl_proto::ObjectTemplate,
    jar_b_asset_id: u32,
}

fn setup() -> Option<Setup> {
    setup_with_holiday(0)
}

fn setup_with_waypoints(waypoints: Waypoints) -> Option<Setup> {
    setup_with_holiday_and_waypoints(0, waypoints)
}

fn setup_with_holiday(active_holiday: i32) -> Option<Setup> {
    setup_with_holiday_and_waypoints(active_holiday, Waypoints::default())
}

fn setup_with_holiday_and_waypoints(active_holiday: i32, waypoints: Waypoints) -> Option<Setup> {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let [schema, identities, items, roles] = [
        "schema/schema.json",
        "world/identities.json",
        "world/items.json",
        "world/roles.json",
    ]
    .map(|p| data.join(p));
    if !schema.exists() || !identities.exists() || !items.exists() || !roles.exists() {
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema).unwrap());
    let templates = sl_proto::Templates::load(&schema, &identities).unwrap();
    let items = ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap();
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(roles).unwrap()).unwrap();
    let pickup = templates
        .prefabs
        .values()
        .find(|t| t.behaviour_index(scp330::PICKUP).is_some())
        .unwrap();
    let bowl = templates
        .prefabs
        .values()
        .find(|t| t.object == "SCP-330" && t.behaviour_index(scp330::BOWL).is_some())
        .unwrap();
    let factory = PlayerFactory::new(
        schema.clone(),
        &templates,
        PlayerConfig::default(),
        active_holiday,
    )
    .unwrap();
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig {
            active_holiday,
            ..SessionConfig::default()
        },
        schema,
        RoleSpawnpoints::new(&roles, &sl_mapgen::Facility::default(), &mut rng),
        waypoints,
        None,
        20,
    );
    session.set_inventories(Inventories::new(items));
    session.add_pickup_template(item::SCP330, pickup.clone(), Some(0.15));
    let jar = templates
        .prefabs
        .values()
        .find(|prefab| prefab.object == "SCP244APickup Variant")
        .unwrap()
        .clone();
    session.add_pickup_template(item::SCP244A, jar.clone(), Some(3.9));
    let jar_b = templates
        .prefabs
        .values()
        .find(|prefab| prefab.object == "SCP244BPickup Variant")
        .unwrap();
    session.add_pickup_template(item::SCP244B, jar_b.clone(), Some(3.4));
    let mut players = Players::new(factory, "salt".into());
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let bowl_id = world.spawn(&mut server, instantiate(bowl), None, 0.0);
    session.force_start(&mut world, 0.0);
    session.register_facility_object(
        bowl_id,
        bowl,
        [0.0; 3],
        [0.0, 0.0, 0.0, 1.0],
        None,
        &mut world,
    );
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap();
        session.on_player_added(conn);
        session.set_role(
            conn,
            role::CLASS_D,
            &players,
            &mut world,
            &mut server,
            0.0,
            &mut rng,
        );
    }
    Some(Setup {
        session,
        players,
        world,
        server,
        bowl: bowl_id,
        pickup_asset_id: pickup.asset_id,
        jar,
        jar_b_asset_id: jar_b.asset_id,
    })
}

impl Setup {
    fn grant(&mut self, conn: ConnectionId, candy: Candy) -> u16 {
        self.session
            .inventories_mut()
            .unwrap()
            .grant_candy(
                conn,
                candy,
                &self.players,
                &self.world,
                &mut self.server,
                0.0,
            )
            .unwrap()
    }

    fn equip(&mut self, conn: ConnectionId, serial: u16) {
        assert_eq!(
            self.session.inventories_mut().unwrap().select_serial(
                conn,
                serial,
                &self.players,
                &mut self.world
            ),
            Some((serial, item::SCP330))
        );
    }

    fn select(&mut self, conn: ConnectionId, serial: u16, index: i8, now: f64) -> bool {
        let mut payload = NetworkWriter::new();
        payload.write_u16(serial).write_i8(index);
        self.session.on_candy_selection(
            conn,
            payload.as_bytes(),
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
        )
    }

    fn step(&mut self, now: f64) {
        self.session.update(
            &self.players,
            &mut self.world,
            &mut self.server,
            &[(1, "first".into()), (2, "second".into())],
            now,
        );
    }

    fn candy(&self, conn: ConnectionId, serial: u16) -> Option<&[Candy]> {
        self.session.inventories().unwrap().candies(conn, serial)
    }

    fn pickup(&self) -> u32 {
        self.world
            .objects()
            .find(|(_, object)| object.asset_id == self.pickup_asset_id)
            .unwrap()
            .0
    }

    fn search(&mut self, conn: ConnectionId, net_id: u32, now: f64) {
        let mut request = NetworkWriter::new();
        request
            .write_u8(7)
            .write_u32(net_id)
            .write_f64(now)
            .write_f64(now);
        assert!(self.session.on_search(
            conn,
            message_id(sl_game::pickups::SEARCH_REQUEST),
            request.as_bytes(),
            &mut self.world,
            &mut self.server,
            now
        ));
        self.step(now + 0.9);
    }

    fn jar_state(&self, net_id: u32, name: &str) -> u8 {
        let component = self
            .jar
            .behaviour_index("InventorySystem.Items.Usables.Scp244.Scp244DeployablePickup")
            .unwrap();
        let index = self.jar.behaviours[component].sync_var_index(name).unwrap();
        self.world.get(net_id).unwrap().components[component]
            .state()
            .sync_vars
            .get(index)[0]
    }

    /// The client-visible `Hypothermia` effect intensity (the `_syncIntensity` list entry).
    fn effect_intensity(&self, conn: ConnectionId) -> u8 {
        let component = self
            .players
            .factory
            .component_index("PlayerEffectsController")
            .unwrap() as usize;
        let hypothermia = self
            .players
            .factory
            .effect_index("InventorySystem.Items.Usables.Scp244.Hypothermia.Hypothermia")
            .unwrap();
        self.world
            .get(self.players.get(conn).unwrap().net_id)
            .unwrap()
            .components[component]
            .state()
            .lists[0]
            .items()[hypothermia][0]
    }

    fn deploy_jar(&mut self, position: [f32; 3]) -> u32 {
        self.session
            .place_pickup(
                &sl_mapgen::pickups::SpawnedPickup {
                    item_type: item::SCP244A,
                    position,
                    rotation: [1.0, 0.0, 0.0, 0.0],
                    weight: Some(3.9),
                    locked: false,
                    source: sl_mapgen::pickups::PickupSource::Spawnpoint("fixture".into()),
                    deferred: None,
                },
                &mut self.world,
                &mut self.server,
                0.0,
            )
            .unwrap()
    }
}

#[test]
fn selection_is_timed_and_individual_candy_is_transferable() {
    let Some(mut s) = setup() else { return };
    let serial = s.grant(1, Candy::Blue);
    assert_eq!(s.grant(1, Candy::Yellow), serial);
    s.equip(1, serial);
    assert!(!s.select(1, serial, 0, 0.0));
    assert!(s.select(2, serial, 1, 0.0));
    assert_eq!(
        s.candy(1, serial),
        Some([Candy::Blue, Candy::Yellow].as_slice())
    );
    assert!(s.select(1, serial, 1, 0.0));
    s.step(1.0);
    assert_eq!(s.session.health(1).unwrap().ahp.value(), 0.0);
    s.step(1.6);
    assert_eq!(s.session.health(1).unwrap().ahp.value(), 30.0);
    assert_eq!(s.candy(1, serial), Some([Candy::Yellow].as_slice()));
    assert_eq!(s.session.inventories().unwrap().current(1), None);
    s.equip(1, serial);
    assert!(s.select(1, serial, -1, 1.7));
    assert_eq!(s.candy(1, serial), None);
    let pickup = s.pickup();
    s.search(2, pickup, 1.8);
    assert!(s.world.get(pickup).is_none());
    let new_serial = s
        .session
        .inventory_items(2)
        .into_iter()
        .find(|&(_, t)| t == item::SCP330)
        .unwrap()
        .0;
    assert_ne!(new_serial, serial);
    assert_eq!(s.candy(2, new_serial), Some([Candy::Yellow].as_slice()));
}

/// `Scp330NetworkHandler.ServerSelectCandy` replaces `CurrentUsable` unconditionally:
/// selecting another candy mid-eat restarts the use timer with the new candy and leaves
/// the previously selected one in the bag (no eating-in-progress guard in the handler).
#[test]
fn reselecting_candy_restarts_eating_with_the_new_selection() {
    let Some(mut s) = setup() else { return };
    let serial = s.grant(1, Candy::Blue);
    assert_eq!(s.grant(1, Candy::Yellow), serial);
    s.equip(1, serial);
    // Start eating Blue (index encoded as 1) at t=0; use time is in (1.0, 1.6].
    assert!(s.select(1, serial, 1, 0.0));
    s.step(1.0);
    assert_eq!(s.session.health(1).unwrap().ahp.value(), 0.0);
    // Re-select Yellow (encoded 2) mid-eat: the native handler replaces the pending
    // use, so Blue is NOT eaten at its original finish and Yellow's timer restarts now.
    assert!(s.select(1, serial, 2, 1.0));
    s.step(1.6);
    assert_eq!(
        s.session.health(1).unwrap().ahp.value(),
        0.0,
        "Blue was eaten despite the re-selection"
    );
    assert_eq!(
        s.candy(1, serial),
        Some([Candy::Blue, Candy::Yellow].as_slice())
    );
    // Yellow finishes one use-time after the re-selection, not after t=0.
    s.step(2.6);
    assert_eq!(s.candy(1, serial), Some([Candy::Blue].as_slice()));
    // Blue was never consumed by the abandoned first selection; eating it now applies it.
    s.equip(1, serial);
    assert!(s.select(1, serial, 1, 2.7));
    s.step(4.3);
    assert_eq!(s.session.health(1).unwrap().ahp.value(), 30.0);
    assert_eq!(s.candy(1, serial), None);
}

#[test]
fn dropping_a_bag_and_collecting_only_what_fits_preserves_the_remaining_candy() {
    let Some(mut s) = setup() else { return };
    let bag = s.grant(1, Candy::Purple);
    s.grant(1, Candy::Blue);
    let mut receiving = 0;
    for _ in 0..MAX_CANDIES - 1 {
        receiving = s.grant(2, Candy::Red);
    }
    let [lo, hi] = bag.to_le_bytes();
    assert!(s.session.on_drop(
        1,
        &[lo, hi, 0],
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0
    ));
    let pickup = s.pickup();
    s.search(2, pickup, 0.1);
    assert!(s.world.get(pickup).is_some());
    assert_eq!(s.candy(2, receiving).unwrap().last(), Some(&Candy::Purple));
    assert_eq!(s.candy(2, receiving).unwrap().len(), MAX_CANDIES);
    s.search(1, pickup, 1.1);
    assert_eq!(s.candy(1, bag), Some([Candy::Blue].as_slice()));
    assert!(s.world.get(pickup).is_none());
}

#[test]
fn bowl_enforces_the_cooldown_and_punishes_the_third_take() {
    let Some(mut s) = setup() else { return };
    assert!(s.session.candy_bowl_handles(s.bowl));
    let take = |s: &mut Setup, now| {
        s.session
            .interact_candy_bowl(1, s.bowl, 0, &s.players, &mut s.world, &mut s.server, now);
    };
    take(&mut s, 0.0);
    let bag = s
        .session
        .inventory_items(1)
        .into_iter()
        .find(|&(_, t)| t == item::SCP330)
        .unwrap()
        .0;
    take(&mut s, 0.05);
    assert_eq!(s.candy(1, bag).unwrap().len(), 1);
    take(&mut s, 0.11);
    assert!(!s.session.has_severed_hands(1));
    take(&mut s, 0.22);
    assert_eq!(s.candy(1, bag).unwrap().len(), 3);
    assert!(s.session.has_severed_hands(1));
    assert!(!s.session.can_interact(1));
    assert_eq!(
        function_hash("System.Void Interactables.Interobjects.Scp330Interobject::RpcMakeSound()"),
        1231574529u32 as u16
    );
}

#[test]
fn red_candy_regenerates_health_after_the_use() {
    let Some(mut s) = setup() else { return };
    assert!(
        s.session
            .set_health(1, 40.0, &s.players, &mut s.server, 0.0)
    );
    let serial = s.grant(1, Candy::Red);
    s.equip(1, serial);
    assert!(s.select(1, serial, 1, 0.0));
    s.step(1.6);
    s.step(6.6);
    let recovered = s.session.health(1).unwrap().health;
    assert!((84.0..=85.0).contains(&recovered), "{recovered}");
}

#[test]
fn scp244_use_deploys_and_the_active_jar_takes_longer_to_collect() {
    let Some(mut s) = setup() else { return };
    let inventory = s.session.inventories_mut().unwrap();
    let serial = inventory
        .give(
            1,
            item::SCP244A,
            1,
            &s.players,
            &mut s.world,
            &mut s.server,
            0.0,
        )
        .unwrap();
    assert_eq!(
        inventory.select_serial(1, serial, &s.players, &mut s.world),
        Some((serial, item::SCP244A))
    );
    let [lo, hi] = serial.to_le_bytes();
    assert!(s.session.on_usable(1, &[0, lo, hi], &mut s.server, 0.0));
    s.step(1.0);
    assert!(
        s.world
            .objects()
            .all(|(_, object)| object.asset_id != s.jar.asset_id)
    );
    s.step(2.2);
    let net_id = s
        .world
        .objects()
        .find(|(_, object)| object.asset_id == s.jar.asset_id)
        .expect("regenerate items.json to deploy SCP-244")
        .0;
    assert_eq!(s.jar_state(net_id, "_syncState"), 1);
    for quarter in 9..72 {
        s.step(f64::from(quarter) / 4.0);
    }
    assert!(s.jar_state(net_id, "_syncSizePercent") > 200);
    assert!(
        s.session.health(1).unwrap().health < 100.0,
        "Hypothermia should deal damage in the fog"
    );
    s.search(2, net_id, 18.0);
    assert!(
        !s.session
            .inventory_items(2)
            .contains(&(serial, item::SCP244A))
    );
    s.step(27.0);
    assert!(
        s.session
            .inventory_items(2)
            .contains(&(serial, item::SCP244A))
    );
    assert_eq!(
        s.jar_state(net_id, "_syncState"),
        3,
        "fog lingers after pickup"
    );
    s.step(38.0);
    s.step(49.0);
    assert!(s.world.get(net_id).is_none());
}

/// Full cycle: collect the active jar (its fog lingers at the old spot), then
/// use it again — the redeployed jar is a new live cloud that must outlive the
/// old object's expiry instead of being destroyed with it.
#[test]
fn scp244_redeploy_after_pickup_outlives_the_old_cloud() {
    let Some(mut s) = setup() else { return };
    let inventory = s.session.inventories_mut().unwrap();
    let serial = inventory
        .give(
            1,
            item::SCP244A,
            1,
            &s.players,
            &mut s.world,
            &mut s.server,
            0.0,
        )
        .unwrap();
    assert_eq!(
        inventory.select_serial(1, serial, &s.players, &mut s.world),
        Some((serial, item::SCP244A))
    );
    let [lo, hi] = serial.to_le_bytes();
    assert!(s.session.on_usable(1, &[0, lo, hi], &mut s.server, 0.0));
    s.step(2.2);
    let old_id = s
        .world
        .objects()
        .find(|(_, object)| object.asset_id == s.jar.asset_id)
        .expect("regenerate items.json to deploy SCP-244")
        .0;
    for quarter in 9..72 {
        s.step(f64::from(quarter) / 4.0);
    }
    s.search(2, old_id, 18.0);
    s.step(27.0);
    assert!(
        s.session
            .inventory_items(2)
            .contains(&(serial, item::SCP244A)),
        "second player must collect the deployed jar first"
    );
    assert_eq!(
        s.jar_state(old_id, "_syncState"),
        3,
        "fog lingers after pickup"
    );

    // Carry and use the same serial again: a fresh jar object deploys.
    assert_eq!(
        s.session
            .inventories_mut()
            .unwrap()
            .select_serial(2, serial, &s.players, &mut s.world),
        Some((serial, item::SCP244A))
    );
    assert!(s.session.on_usable(2, &[0, lo, hi], &mut s.server, 27.0));
    s.step(29.2);
    let new_id = s
        .world
        .objects()
        .find(|(id, object)| *id != old_id && object.asset_id == s.jar.asset_id)
        .expect("redeploy must spawn a new jar object")
        .0;
    assert_ne!(new_id, old_id);
    assert_eq!(s.jar_state(new_id, "_syncState"), 1);

    // The old picked-up cloud expires on its own schedule (gone by t=49 in the
    // collect test above); the redeployed cloud must survive that expiry.
    s.step(49.0);
    assert!(
        s.world.get(old_id).is_none(),
        "old cloud object must expire"
    );
    assert!(
        s.world.get(new_id).is_some(),
        "redeployed jar must not expire with it"
    );
    assert_eq!(s.jar_state(new_id, "_syncState"), 1);
    assert!(s.jar_state(new_id, "_syncSizePercent") > 0);
}

#[test]
fn scp244b_can_spawn_deployed_in_an_eligible_hcz_room() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let map_path = root.join("world/mapgen.json");
    if !map_path.exists() {
        return;
    }
    let Some(mut s) = setup() else { return };
    let map = sl_mapgen::MapGenData::load(map_path).unwrap();
    let mut facility = sl_mapgen::MapGenerator::new(&map).unwrap().generate(12345);
    let schema = sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap();
    let unnamed = schema.enum_value("RoomName", "Unnamed").unwrap() as i32;
    facility.rooms.retain(|room| {
        room.name == unnamed && room.zone == sl_game::zones::zone::HEAVY_CONTAINMENT
    });
    facility.rooms.truncate(1);
    let room = &facility.rooms[0];
    let mut certain = rand::rngs::mock::StepRng::new(0, 0);
    let id = s
        .session
        .spawn_scp244b(&facility, &mut certain, &mut s.world, &mut s.server, 0.0)
        .unwrap()
        .unwrap();
    let jar = s.world.get(id).unwrap();
    assert_eq!(jar.asset_id, s.jar_b_asset_id);
    assert_eq!(
        jar.position,
        [room.position[0], room.position[1] + 1.0, room.position[2]]
    );
}

#[test]
fn scp244_spreads_through_each_open_door_and_leaves_cold_to_decay() {
    let waypoints = Waypoints::from_net_ids(vec![(1, [0.0, 100.0, 0.0])]);
    let Some(mut s) = setup_with_waypoints(waypoints) else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let template = templates
        .prefabs
        .values()
        .find(|template| template.object == "HCZ BreakableDoor")
        .unwrap();
    let rotation = [0.0, 0.0, 0.0, 1.0];
    let room_name = schema.enum_value("RoomName", "Unnamed").unwrap() as i32;
    let room_shape = schema.enum_value("RoomShape", "Undefined").unwrap() as i32;
    let mut doors = Doors::new(schema);
    let [east, north] = [[7.5, 100.0, 0.0], [0.0, 100.0, 7.5]].map(|position| {
        let mut object = instantiate(template);
        object.position = position;
        let id = s.world.spawn(&mut s.server, object, None, 0.0);
        doors.add(id, template, position, rotation);
        doors.set_open(&mut s.world, id, false);
        id
    });
    let facility = sl_mapgen::Facility {
        rooms: [[0.0, 100.0, 0.0], [15.0, 100.0, 0.0], [0.0, 100.0, 15.0]]
            .into_iter()
            .map(|position| sl_mapgen::SpawnedRoom {
                room: String::new(),
                prefab: String::new(),
                name: room_name,
                shape: room_shape,
                zone: sl_game::zones::zone::HEAVY_CONTAINMENT,
                position,
                rotation,
                world_bounds: Some([
                    [position[0] - 7.5, 100.0, position[2] - 7.5],
                    [position[0] + 7.5, 105.0, position[2] + 7.5],
                ]),
                duplicate_id: 0,
                coords: None,
                identities: Vec::new(),
            })
            .collect(),
        ..Default::default()
    };
    s.session.set_rooms(sl_game::zones::Rooms::new(&facility));
    s.session.register_fog_doors(&doors);
    s.session.set_role(
        2,
        role::FACILITY_GUARD,
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0,
        &mut rand::thread_rng(),
    );
    let firearm = s
        .session
        .inventory_items(2)
        .into_iter()
        .find(|&(_, item)| item == item::GUN_FSP9)
        .unwrap()
        .0;
    s.session
        .select_inventory_item(2, firearm, &s.players, &mut s.world, &mut s.server, 0.0);
    assert!(s.session.teleport(1, [4.8, 100.0, 0.0], &mut s.server, 0.0));
    assert!(s.session.teleport(2, [8.8, 100.0, 0.0], &mut s.server, 0.0));
    let jar = s.deploy_jar([4.8, 100.3, 0.0]);
    let factory = &s.players.factory;
    let component = factory.component_index("PlayerEffectsController").unwrap() as usize;
    let hypothermia = factory
        .effect_index("InventorySystem.Items.Usables.Scp244.Hypothermia.Hypothermia")
        .unwrap();
    let intensity = |s: &Setup, conn| {
        s.world
            .get(s.players.get(conn).unwrap().net_id)
            .unwrap()
            .components[component]
            .state()
            .lists[0]
            .items()[hypothermia][0]
    };
    let ready = [(1, "first".into()), (2, "second".into())];
    let step = |s: &mut Setup, doors: &mut Doors, frames: std::ops::Range<u32>| {
        for frame in frames {
            let now = f64::from(frame) * 0.05;
            doors.update(&mut s.world, 0.05);
            s.session.update_with_doors(
                &s.players,
                &mut s.world,
                &mut s.server,
                &ready,
                Some(doors),
                now,
                now,
                0.05,
            );
        }
    };
    step(&mut s, &mut doors, 0..100);
    assert!(
        intensity(&s, 1) > 1,
        "role inside should be exposed, state {}, size {}, intensity {}",
        s.jar_state(jar, "_syncState"),
        s.jar_state(jar, "_syncSizePercent"),
        intensity(&s, 1),
    );
    assert_eq!(intensity(&s, 2), 0, "the closed east door limits exposure");

    doors.set_open(&mut s.world, north, true);
    step(&mut s, &mut doors, 100..140);
    assert_eq!(
        intensity(&s, 2),
        0,
        "the north door cannot open the east bound"
    );
    doors.set_open(&mut s.world, east, true);
    // `UpdateConditions` gates the bound on `IsConsideredOpen`, so the leaf must clear 0.7
    // before the fog crosses; the smoothed bounds then grow over the following frames.
    step(&mut s, &mut doors, 140..141);
    assert_eq!(
        intensity(&s, 2),
        0,
        "the first animation tick does not admit fog"
    );
    let mut admitted = None;
    for frame in 141..260 {
        step(&mut s, &mut doors, frame..frame + 1);
        if intensity(&s, 2) > 1 && admitted.is_none() {
            admitted = Some(frame);
        }
    }
    assert!(
        admitted.is_some_and(|frame| frame > 140),
        "opening east admits fog once the leaf clears the considered-open threshold"
    );

    let firearms = &s.session.inventories().unwrap().firearms;
    let template = firearms.templates.get(item::GUN_FSP9).unwrap();
    let aim = template.inaccuracy_tmpl.ads_sync_id.unwrap();
    let normal_speed = template.attachments_value(
        firearms.get(firearm).unwrap().code,
        sl_game::firearms::param::ADS_SPEED_MULTIPLIER,
    ) / 0.28;
    let mut command = NetworkWriter::new();
    sl_game::firearms::write_autosync(&mut command, firearm, item::GUN_FSP9, &[aim, 1]);
    assert!(s.session.on_autosync(2, command.as_bytes(), 9.0));
    step(&mut s, &mut doors, 260..262);
    let aimed = &s
        .session
        .inventories()
        .unwrap()
        .firearms
        .get(firearm)
        .unwrap()
        .inaccuracy;
    assert!(aimed.ads_target());
    assert!(
        (0.0..normal_speed * 0.05 - 0.005).contains(&aimed.ads_amount()),
        "Hypothermia should slow an automatic firearm's ADS transition"
    );

    doors.set_open(&mut s.world, east, false);
    let mut lingering = false;
    // The door closes over its animation; fog keeps passing until the leaf drops back below the
    // considered-open threshold, then the temperature decays through intensity 1.
    for frame in 262..440 {
        step(&mut s, &mut doors, frame..frame + 1);
        lingering |= intensity(&s, 2) == 1;
    }
    assert!(lingering, "temperature lingers after losing exposure");
    assert_eq!(intensity(&s, 2), 0);
    s.world.destroy(&mut s.server, jar, 18.0);
    step(&mut s, &mut doors, 440..680);
    assert_eq!(intensity(&s, 1), 0);
    assert_eq!(intensity(&s, 2), 0);
}

/// `Hypothermia.Update` skips `UpdateExposure` when `Vitality` or `SpawnProtected` is on.
/// The protected player must stay cold-free while an unprotected player in the same fog
/// still accumulates exposure.
#[test]
fn scp244_spawn_protection_suppresses_exposure() {
    let Some(mut s) = setup() else { return };
    s.session.config.spawn_protect.enabled = true;
    s.session.config.spawn_protect.duration = 60.0;
    s.session.config.spawn_protect.teams = vec![sl_game::roles::team::CLASS_D as i32];
    s.session.set_role(
        1,
        role::CLASS_D,
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0,
        &mut rand::thread_rng(),
    );
    assert!(s.session.effect_intensity(1, "SpawnProtected") > 0);
    assert!(s.session.teleport(1, [0.0, 0.0, 0.0], &mut s.server, 0.0));
    assert!(s.session.teleport(2, [0.0, 0.0, 0.0], &mut s.server, 0.0));
    s.deploy_jar([0.0, 0.0, 1.0]);
    for frame in 0..200 {
        s.step(f64::from(frame) * 0.05);
    }
    assert!(
        s.effect_intensity(2) > 1,
        "the unprotected fixture player stands inside the fog"
    );
    assert_eq!(
        s.effect_intensity(1),
        0,
        "SpawnProtected.CheckPlayer suppresses Hypothermia.UpdateExposure"
    );
}

#[test]
fn scp244_drains_dynamic_shield_and_regeneration_resumes_outside_fog() {
    let waypoints = Waypoints::from_net_ids(vec![(1, [0.0; 3])]);
    let Some(mut s) = setup_with_waypoints(waypoints) else {
        return;
    };
    s.session.set_role(
        1,
        role::SCP_173,
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0,
        &mut rand::thread_rng(),
    );
    assert!(s.session.teleport(1, [0.0; 3], &mut s.server, 0.0));
    assert!(s.session.teleport(2, [30.0, 0.0, 0.0], &mut s.server, 0.0));
    s.deploy_jar([0.0, 1.0, 0.0]);
    let initial = s.session.health(1).unwrap().hume_shield;
    assert!(initial > 0.0);
    for frame in 0..60 {
        s.step(f64::from(frame) * 0.05);
    }
    assert_eq!(s.session.health(1).unwrap().hume_shield, initial);
    for frame in 60..180 {
        s.step(f64::from(frame) * 0.05);
    }
    let depleted = s.session.health(1).unwrap().hume_shield;
    assert!(
        depleted < initial - 10.0,
        "regenerate identities.json for Hypothermia shield drain"
    );
    assert!(s.session.teleport(1, [30.0, 0.0, 0.0], &mut s.server, 9.0));
    s.step(9.2);
    assert!(s.session.health(1).unwrap().hume_shield > depleted);
    s.session.set_role(
        1,
        role::CLASS_D,
        &s.players,
        &mut s.world,
        &mut s.server,
        9.3,
        &mut rand::thread_rng(),
    );
    s.step(9.4);
    assert_eq!(s.session.health(1).unwrap().hume_shield, 0.0);
}

/// A jar whose object is destroyed out from under `Searches` (a network destroy, a round teardown
/// or a map command) must not panic in `update_jars` nor leave a player exposed. The retain
/// closure in `update_jars` is the only place the fog notices a vanished jar, and `jar_exposure`
/// must skip the missing object rather than resurrect a stale cloud.
#[test]
fn scp244_forgets_a_jar_whose_object_vanished() {
    let Some(mut s) = setup() else { return };
    s.session.set_role(
        2,
        role::FACILITY_GUARD,
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0,
        &mut rand::thread_rng(),
    );
    assert!(s.session.teleport(1, [0.0, 0.0, 0.0], &mut s.server, 0.0));
    assert!(s.session.teleport(2, [30.0, 0.0, 0.0], &mut s.server, 0.0));
    let jar = s.deploy_jar([0.0, 0.0, 1.0]);
    // Let the fog grow until the fixture player at the origin is fully inside it.
    for frame in 0..200 {
        s.step(f64::from(frame) * 0.05);
    }
    let exposed = s.effect_intensity(1);
    assert!(exposed > 0, "the fixture player stands inside the fog");

    // Destroy the object without going through the pickup paths.
    s.world.destroy(&mut s.server, jar, 10.0);
    assert!(s.world.get(jar).is_none(), "the jar object is gone");
    for frame in 200..900 {
        s.step(f64::from(frame) * 0.05);
    }

    assert_eq!(
        s.effect_intensity(1),
        0,
        "a vanished jar leaves no lingering cloud"
    );
}

/// A player who drops inside the fog and rejoins starts clean. `on_player_added` only registers
/// the connection, so `cold` must be gone: a rejoined player respawned outside the cloud shows no
/// effect, whereas stale temperature would keep `Hypothermia` active at intensity 1.
#[test]
fn scp244_rejoin_starts_without_the_previous_cold() {
    let Some(mut s) = setup() else { return };
    s.session.set_role(
        2,
        role::FACILITY_GUARD,
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0,
        &mut rand::thread_rng(),
    );
    assert!(s.session.teleport(1, [30.0, 0.0, 0.0], &mut s.server, 0.0));
    assert!(s.session.teleport(2, [0.0, 0.0, 0.0], &mut s.server, 0.0));
    let jar = s.deploy_jar([0.0, 0.0, 1.0]);
    // Grow the fog over the player and let the temperature build.
    for frame in 0..200 {
        s.step(f64::from(frame) * 0.05);
    }
    assert!(
        s.effect_intensity(2) > 1,
        "the leaving player is deep in the fog"
    );

    // Drop the connection the way the server does: the player object is destroyed with it, then
    // a fresh connection joins. Remove the cloud first so a leftover intensity cannot be a fresh
    // exposure: only a stale cold could keep `Hypothermia` alive.
    s.world.destroy(&mut s.server, jar, 10.02);
    s.step(10.03);
    let net_id = s.players.get(2).map(|handle| handle.net_id);
    s.session.on_disconnected(2, net_id);
    s.players
        .on_disconnected(&mut s.world, &mut s.server, 2, 10.05);
    s.session.on_player_added(2);
    s.players
        .on_add_player(&mut s.world, &mut s.server, 2, 10.1)
        .unwrap();
    s.session.set_role(
        2,
        role::FACILITY_GUARD,
        &s.players,
        &mut s.world,
        &mut s.server,
        10.1,
        &mut rand::thread_rng(),
    );
    s.step(10.2);
    assert_eq!(
        s.effect_intensity(2),
        0,
        "a rejoined player keeps no cold from the earlier life"
    );
    s.step(10.4);
    assert_eq!(
        s.effect_intensity(2),
        0,
        "and no stale temperature keeps the effect alive"
    );
}

/// Eat one candy through the real `Scp330Bag.ServerOnUsingCompleted` path. `finish` is the
/// absolute time of the completing update; the effect is applied by that update.
fn eat_at(s: &mut Setup, candy: Candy, finish: f64) {
    eat_at_as(s, 1, candy, finish);
}

fn eat_at_as(s: &mut Setup, conn: ConnectionId, candy: Candy, finish: f64) {
    let start = finish - 5.0;
    let serial = s.grant(conn, candy);
    s.equip(conn, serial);
    assert!(s.select(conn, serial, 1, start));
    s.step(start);
    s.step(finish);
}

fn eat(s: &mut Setup, candy: Candy) {
    eat_at(s, candy, 6.6);
}

#[test]
fn halloween_green_adds_two_hundred_max_health_and_decays_it_after_sugar_high() {
    let Some(mut s) = setup_with_holiday(sl_game::seasonal::holiday::HALLOWEEN) else {
        return;
    };
    let base = s.session.health(1).unwrap().max_health;
    eat_at(&mut s, Candy::Green, 1.6);
    assert_eq!(s.session.effect_intensity(1, "SugarHigh"), 1);
    let boosted = s.session.health(1).unwrap();
    assert_eq!(boosted.max_health, base + 200.0);
    assert_eq!(boosted.health, base + 200.0);
    // `SugarHigh.LateUpdate` removes the 200 point bonus over 10 s after the 20 s effect.
    s.step(28.0);
    assert_eq!(s.session.effect_intensity(1, "SugarHigh"), 0);
    assert_eq!(s.session.health(1).unwrap().max_health, base);
}

#[test]
fn halloween_purple_enables_slow_metabolism_with_the_extracted_ahp_process() {
    let Some(mut s) = setup_with_holiday(sl_game::seasonal::holiday::HALLOWEEN) else {
        return;
    };
    eat_at(&mut s, Candy::Purple, 1.6);
    assert_eq!(s.session.effect_intensity(1, "SlowMetabolism"), 1);
    let amount = s.session.ahp_process_amount_for_test(1).unwrap();
    assert!(
        (329.0..=330.0).contains(&amount),
        "regenerate identities.json for the 330/330/8.25 AHP process: {amount}"
    );
}

#[test]
fn halloween_yellow_enables_sugar_rush_and_blue_resets_everything_but_its_whitelist() {
    let Some(mut s) = setup_with_holiday(sl_game::seasonal::holiday::HALLOWEEN) else {
        return;
    };
    eat_at(&mut s, Candy::Yellow, 1.6);
    assert_eq!(s.session.effect_intensity(1, "SugarRush"), 1);
    // Put an unrelated negative effect on the player before the blue candy clears the list.
    assert!(s.session.set_effect_state_for_test(
        1,
        "CustomPlayerEffects.Poisoned",
        1,
        0.0,
        1.6,
        &s.players,
        &mut s.world,
    ));
    assert_eq!(s.session.effect_intensity(1, "Poisoned"), 1);
    eat_at(&mut s, Candy::Blue, 9.6);
    assert_eq!(s.session.effect_intensity(1, "Poisoned"), 0);
    assert_eq!(s.session.effect_intensity(1, "SugarCrave"), 1);
    assert_eq!(s.session.effect_intensity(1, "MarshmallowEffect"), 1);
    assert_eq!(s.session.ahp_process_amount_for_test(1), Some(450.0));
}

#[test]
fn holiday_only_candies_have_no_effect_outside_their_holiday() {
    let Some(mut s) = setup() else { return };
    eat(&mut s, Candy::Orange);
    assert_eq!(s.session.effect_intensity(1, "OrangeCandy"), 0);
    assert_eq!(s.session.effect_intensity(1, "WhiteCandy"), 0);
    assert_eq!(s.session.effect_intensity(1, "Metal"), 0);
}

#[test]
fn halloween_orange_white_and_gray_candies_enable_their_holiday_effects() {
    let Some(mut s) = setup_with_holiday(sl_game::seasonal::holiday::HALLOWEEN) else {
        return;
    };
    eat_at(&mut s, Candy::Orange, 1.6);
    assert_eq!(s.session.effect_intensity(1, "OrangeCandy"), 1);
    eat_at(&mut s, Candy::White, 9.6);
    assert_eq!(s.session.effect_intensity(1, "OrangeCandy"), 0);
    assert_eq!(s.session.effect_intensity(1, "WhiteCandy"), 1);
    eat_at(&mut s, Candy::Gray, 17.6);
    assert_eq!(s.session.effect_intensity(1, "WhiteCandy"), 0);
    assert_eq!(s.session.effect_intensity(1, "Metal"), 1);
    assert_eq!(s.session.effect_intensity(1, "TemporaryBypass"), 2);
    // `TemporaryBypass.GetPermissions`: the 3 s full bypass also opens every door.
    assert_eq!(
        s.session.door_permissions(1),
        sl_game::doors::permission::ALL
    );
}

#[test]
fn halloween_orange_candy_blinds_enemies_that_look_at_the_eater() {
    let Some(mut s) = setup_with_holiday(sl_game::seasonal::holiday::HALLOWEEN) else {
        return;
    };
    s.session.set_role(
        1,
        role::CLASS_D,
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0,
        &mut rand::thread_rng(),
    );
    s.session.set_role(
        2,
        role::SCIENTIST,
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0,
        &mut rand::thread_rng(),
    );
    assert!(s.session.teleport(1, [0.0, 0.0, 3.0], &mut s.server, 0.0));
    assert!(s.session.teleport(2, [0.0, 0.0, 0.0], &mut s.server, 0.0));
    eat_at(&mut s, Candy::Orange, 1.6);
    s.step(1.7);
    assert_eq!(s.session.effect_intensity(2, "OrangeWitness"), 1);
    assert_eq!(s.session.effect_intensity(2, "Flashed"), 1);
}

#[test]
fn halloween_metal_scales_fall_damage_and_hits_nearby_players() {
    let Some(mut s) = setup_with_holiday(sl_game::seasonal::holiday::HALLOWEEN) else {
        return;
    };
    for (conn, new_role) in [(1, role::CLASS_D), (2, role::SCIENTIST)] {
        s.session.set_role(
            conn,
            new_role,
            &s.players,
            &mut s.world,
            &mut s.server,
            0.0,
            &mut rand::thread_rng(),
        );
    }
    assert!(s.session.teleport(1, [0.0, 0.0, 0.0], &mut s.server, 0.0));
    assert!(s.session.teleport(2, [1.0, 0.0, 0.0], &mut s.server, 0.0));
    eat_at(&mut s, Candy::Gray, 1.6);
    assert_eq!(s.session.effect_intensity(1, "Metal"), 1);
    // The 100 point splash would kill a 100 HP scientist; green candy raises their max health.
    eat_at_as(&mut s, 2, Candy::Green, 6.6);
    let before_faller = s.session.health(1).unwrap().health;
    let before_nearby = s.session.health(2).unwrap().health;
    let handler =
        sl_game::damage::DamageHandler::universal(50.0, sl_game::damage::translation::FALLDOWN);
    let (_, dealt) = s.session.deal_damage(
        1,
        handler,
        None,
        &s.players,
        &mut s.world,
        &mut s.server,
        2.0,
    );
    assert_eq!(dealt, 50.0 * 0.05);
    assert_eq!(before_faller - s.session.health(1).unwrap().health, 2.5);
    assert_eq!(
        before_nearby - s.session.health(2).unwrap().health,
        80.0 + 50.0 * 0.4
    );
}

#[test]
fn halloween_prismatic_saves_from_lethal_damage_and_blocks_the_next_hit() {
    let Some(mut s) = setup_with_holiday(sl_game::seasonal::holiday::HALLOWEEN) else {
        return;
    };
    s.session.set_role(
        1,
        role::CLASS_D,
        &s.players,
        &mut s.world,
        &mut s.server,
        0.0,
        &mut rand::thread_rng(),
    );
    assert!(
        s.session
            .enable_effect(1, "Prismatic", 30.0, &s.players, &mut s.world)
    );
    let lethal =
        sl_game::damage::DamageHandler::universal(500.0, sl_game::damage::translation::BLEEDING);
    s.step(1.0);
    s.session.deal_damage(
        1,
        lethal,
        None,
        &s.players,
        &mut s.world,
        &mut s.server,
        1.0,
    );
    assert_eq!(s.session.health(1).unwrap().health, 1.0);
    assert_eq!(s.session.effect_intensity(1, "Prismatic"), 0);
    let blocked =
        sl_game::damage::DamageHandler::universal(500.0, sl_game::damage::translation::BLEEDING);
    s.step(1.1);
    s.session.deal_damage(
        1,
        blocked,
        None,
        &s.players,
        &mut s.world,
        &mut s.server,
        1.1,
    );
    assert_eq!(s.session.health(1).unwrap().health, 1.0);
    // The immunity expires after 0.25 s; an unprotected hit then lands.
    let landing =
        sl_game::damage::DamageHandler::universal(0.5, sl_game::damage::translation::BLEEDING);
    s.step(1.3);
    let (outcome, _) = s.session.deal_damage(
        1,
        landing,
        None,
        &s.players,
        &mut s.world,
        &mut s.server,
        1.3,
    );
    assert_eq!(
        outcome,
        sl_game::damage::Outcome::Damaged {
            health: 0.5,
            hume_shield: 0.0
        }
    );
}
