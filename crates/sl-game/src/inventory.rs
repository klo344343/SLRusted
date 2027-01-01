//! Player inventories: starting loadouts on role change (`InventoryItemProvider`,
//! `StartingInventories`), the client's item list (`TargetRefreshItems`, `TargetRefreshAmmo`),
//! selecting an item (`CmdSelectItem` → `CurItem`) and the door permissions of the held keycard.
//!
//! Items are tracked by type and serial; firearms work (see `firearms`), and the
//! remaining item behaviour is implemented in the item modules (`medicines`
//! consumables, `grenades` throwables, SCP usable items) and wired in `session`.

use std::collections::{BTreeMap, HashMap, HashSet};

use mirror_proto::{NetworkReader, NetworkWriter, RemoteCall, function_hash};
use serde::Deserialize;
use serde_json::json;
use sl_net::server::RELIABLE;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer};

use crate::dummy_keys::{self, Descriptor};
use crate::firearms::{
    AddReason, AmmoBank, DropAction, Effect, FirearmTemplates, Firearms, OwnerContext,
};
use crate::hume_shield::HumeProvider;
use crate::jailbird::{JailbirdTemplate, Jailbirds};
use crate::marshmallow::{BLOCKED_INTERACTIONS, MarshmallowTemplate, Marshmallows};
use crate::microhid::{MicroHidTemplate, MicroHids};
use crate::motor::MobilityModifiers;
use crate::players::Players;
use crate::roles::role;
use crate::scp330::{Candy, MAX_CANDIES};
use crate::scp1509::{Scp1509Template, Scp1509s};

const INVENTORY: &str = "InventorySystem.Inventory";
pub const CMD_SELECT_ITEM: &str =
    "System.Void InventorySystem.Inventory::CmdSelectItem(System.UInt16)";
pub const CMD_DROP_ITEM: &str =
    "System.Void InventorySystem.Inventory::CmdDropItem(System.UInt16,System.Boolean)";
pub const CMD_DROP_AMMO: &str =
    "System.Void InventorySystem.Inventory::CmdDropAmmo(System.Byte,System.UInt16)";
pub const CMD_CONFIRM_ACQUISITION: &str =
    "System.Void InventorySystem.Inventory::CmdConfirmAcquisition(System.UInt16[])";
const TARGET_REFRESH_ITEMS: &str = "System.Void InventorySystem.Inventory::TargetRefreshItems(InventorySystem.Items.Identifiers.ItemIdentifier[])";
const TARGET_REFRESH_AMMO: &str =
    "System.Void InventorySystem.Inventory::TargetRefreshAmmo(System.Byte[],System.UInt16[])";

/// `ItemType` values the server handles by type.
pub mod item {
    pub const NONE: i32 = -1;
    pub const KEYCARD_JANITOR: i32 = 0;
    pub const KEYCARD_SCIENTIST: i32 = 1;
    pub const KEYCARD_RESEARCH_COORDINATOR: i32 = 2;
    pub const KEYCARD_ZONE_MANAGER: i32 = 3;
    pub const KEYCARD_GUARD: i32 = 4;
    pub const KEYCARD_MTF_PRIVATE: i32 = 5;
    pub const KEYCARD_CONTAINMENT_ENGINEER: i32 = 6;
    pub const KEYCARD_MTF_OPERATIVE: i32 = 7;
    pub const KEYCARD_MTF_CAPTAIN: i32 = 8;
    pub const KEYCARD_FACILITY_MANAGER: i32 = 9;
    pub const KEYCARD_CHAOS_INSURGENCY: i32 = 10;
    pub const KEYCARD_O5: i32 = 11;
    pub const RADIO: i32 = 12;
    pub const GUN_COM15: i32 = 13;
    pub const MEDKIT: i32 = 14;
    pub const FLASHLIGHT: i32 = 15;
    pub const MICRO_HID: i32 = 16;
    pub const SCP500: i32 = 17;
    pub const SCP207: i32 = 18;
    pub const AMMO_12GAUGE: i32 = 19;
    pub const GUN_E11SR: i32 = 20;
    pub const GUN_CROSSVEC: i32 = 21;
    pub const AMMO_556: i32 = 22;
    pub const GUN_FSP9: i32 = 23;
    pub const GUN_LOGICER: i32 = 24;
    pub const GRENADE_HE: i32 = 25;
    pub const GRENADE_FLASH: i32 = 26;
    pub const AMMO_44CAL: i32 = 27;
    pub const AMMO_762: i32 = 28;
    pub const AMMO_9: i32 = 29;
    pub const GUN_COM18: i32 = 30;
    pub const SCP018: i32 = 31;
    pub const SCP268: i32 = 32;
    pub const ADRENALINE: i32 = 33;
    pub const PAINKILLERS: i32 = 34;
    pub const COIN: i32 = 35;
    pub const ARMOR_LIGHT: i32 = 36;
    pub const ARMOR_COMBAT: i32 = 37;
    pub const ARMOR_HEAVY: i32 = 38;
    pub const GUN_REVOLVER: i32 = 39;
    pub const GUN_AK: i32 = 40;
    pub const GUN_SHOTGUN: i32 = 41;
    pub const SCP330: i32 = 42;
    pub const SCP2176: i32 = 43;
    pub const SCP244A: i32 = 44;
    pub const SCP244B: i32 = 45;
    pub const SCP1853: i32 = 46;
    pub const PARTICLE_DISRUPTOR: i32 = 47;
    pub const GUN_COM45: i32 = 48;
    pub const SCP1576: i32 = 49;
    pub const JAILBIRD: i32 = 50;
    pub const ANTI_SCP207: i32 = 51;
    pub const GUN_FRMG0: i32 = 52;
    pub const GUN_A7: i32 = 53;
    pub const LANTERN: i32 = 54;
    pub const SCP1344: i32 = 55;
    pub const SNOWBALL: i32 = 56;
    pub const COAL: i32 = 57;
    pub const SPECIAL_COAL: i32 = 58;
    pub const SCP1507_TAPE: i32 = 59;
    pub const DEBUG_RAGDOLL_MOVER: i32 = 60;
    pub const SURFACE_ACCESS_PASS: i32 = 61;
    pub const GUN_SCP127: i32 = 62;
    pub const KEYCARD_CUSTOM_TASK_FORCE: i32 = 63;
    pub const KEYCARD_CUSTOM_SITE02: i32 = 64;
    pub const KEYCARD_CUSTOM_MANAGEMENT: i32 = 65;
    pub const KEYCARD_CUSTOM_METAL_CASE: i32 = 66;
    pub const MARSHMALLOW: i32 = 67;
    pub const SCP1509: i32 = 68;
    pub const SCP021J: i32 = 69;
}

/// `ItemCategory`.
pub mod category {
    pub const NONE: i32 = 0;
    pub const KEYCARD: i32 = 1;
    pub const MEDICAL: i32 = 2;
    pub const RADIO: i32 = 3;
    pub const FIREARM: i32 = 4;
    pub const GRENADE: i32 = 5;
    pub const SCP_ITEM: i32 = 6;
    pub const SPECIAL_WEAPON: i32 = 7;
    pub const AMMO: i32 = 8;
    pub const ARMOR: i32 = 9;
}

/// `KeycardItem` types: the stock cards, the surface pass and the custom cards
/// (`items.json` category `Keycard`).
pub fn is_keycard(item_type: i32) -> bool {
    matches!(
        item_type,
        item::KEYCARD_JANITOR
            ..=item::KEYCARD_O5
                | item::SURFACE_ACCESS_PASS
                | item::KEYCARD_CUSTOM_TASK_FORCE
                | item::KEYCARD_CUSTOM_SITE02
                | item::KEYCARD_CUSTOM_MANAGEMENT
                | item::KEYCARD_CUSTOM_METAL_CASE
    )
}

/// Lights toggled by their holder.
fn is_light(item_type: i32) -> bool {
    matches!(item_type, item::FLASHLIGHT | item::LANTERN)
}

/// `Consumable.OnEffectsActivated` of the medical items: instant heal, AHP, and regeneration
/// (seconds, the health it restores).
type MedicineEffects = (f32, f32, Option<(f64, f32)>);

fn medicine_effects(item_type: i32) -> Option<MedicineEffects> {
    Some(match item_type {
        // Medkit: ServerHeal(65).
        item::MEDKIT => (65.0, 0.0, None),
        // Scp500: ServerHeal(100), then 100 over 10 s.
        item::SCP500 => (100.0, 0.0, Some((10.0, 100.0))),
        // Scp207.InstantHealth: ServerHeal(30); the session handles the effect stacks.
        item::SCP207 => (30.0, 0.0, None),
        // AntiScp207: no instant heal; the session handles the effect stacks.
        item::ANTI_SCP207 => (0.0, 0.0, None),
        // Scp1853: no instant heal; the session enables CustomPlayerEffects.Scp1853.
        item::SCP1853 => (0.0, 0.0, None),
        // Scp021J: the session replaces the artificial health with the evil process.
        item::SCP021J => (0.0, 0.0, None),
        // Painkillers: 50 over 15 s.
        item::PAINKILLERS => (0.0, 0.0, Some((15.0, 50.0))),
        // Adrenaline: 40 AHP. Session handles stamina and Invigorated.
        item::ADRENALINE => (0.0, 40.0, None),
        _ => return None,
    })
}

/// A player's items and ammo over their limits: (connection, serials, (ammo type, amount)).
pub type Overflow = (ConnectionId, Vec<u16>, Vec<(i32, u16)>);

/// `UserInventory` limit for non-ammo items.
const MAX_ITEMS: usize = 8;
/// `ItemTierFlags.Common` from the schema.
const COMMON_TIER: u32 = 0;

/// `StartingInventories.DefinedInventories.ContainsKey`: the roles with a loadout.
pub fn has_defined_loadout(r: i8) -> bool {
    matches!(
        r,
        role::SCIENTIST
            | role::FACILITY_GUARD
            | role::NTF_PRIVATE
            | role::NTF_SERGEANT
            | role::NTF_SPECIALIST
            | role::NTF_CAPTAIN
            | role::CHAOS_CONSCRIPT
            | role::CHAOS_RIFLEMAN
            | role::CHAOS_MARAUDER
            | role::CHAOS_REPRESSOR
    )
}

/// `StartingInventories.DefinedInventories`: items and reserve ammo (roles spawned so far).
fn loadout(r: i8) -> (&'static [i32], &'static [(i32, u16)]) {
    use item::*;
    match r {
        role::SCIENTIST => (&[KEYCARD_SCIENTIST, MEDKIT], &[]),
        role::FACILITY_GUARD => (
            &[
                KEYCARD_GUARD,
                GUN_FSP9,
                MEDKIT,
                GRENADE_FLASH,
                RADIO,
                ARMOR_LIGHT,
            ],
            &[(AMMO_9, 60)],
        ),
        role::NTF_PRIVATE => (
            &[
                KEYCARD_MTF_OPERATIVE,
                GUN_CROSSVEC,
                MEDKIT,
                RADIO,
                ARMOR_COMBAT,
            ],
            &[(AMMO_9, 160), (AMMO_556, 40)],
        ),
        role::NTF_SERGEANT => (
            &[
                KEYCARD_MTF_OPERATIVE,
                GUN_E11SR,
                MEDKIT,
                GRENADE_HE,
                RADIO,
                ARMOR_COMBAT,
            ],
            &[(AMMO_9, 40), (AMMO_556, 120)],
        ),
        role::NTF_SPECIALIST => (
            &[
                KEYCARD_MTF_OPERATIVE,
                GUN_E11SR,
                MEDKIT,
                MEDKIT,
                GRENADE_HE,
                RADIO,
                ARMOR_COMBAT,
            ],
            &[(AMMO_9, 40), (AMMO_556, 150)],
        ),
        role::NTF_CAPTAIN => (
            &[
                KEYCARD_MTF_CAPTAIN,
                GUN_FRMG0,
                ADRENALINE,
                MEDKIT,
                GRENADE_HE,
                RADIO,
                ARMOR_HEAVY,
            ],
            &[(AMMO_9, 40), (AMMO_556, 230)],
        ),
        role::CHAOS_CONSCRIPT => (
            &[
                KEYCARD_CHAOS_INSURGENCY,
                GUN_AK,
                MEDKIT,
                MEDKIT,
                PAINKILLERS,
                ARMOR_COMBAT,
            ],
            &[(AMMO_762, 150), (AMMO_12GAUGE, 14)],
        ),
        role::CHAOS_RIFLEMAN => (
            &[
                KEYCARD_CHAOS_INSURGENCY,
                GUN_AK,
                MEDKIT,
                PAINKILLERS,
                ARMOR_COMBAT,
            ],
            &[(AMMO_762, 120), (AMMO_12GAUGE, 7)],
        ),
        role::CHAOS_MARAUDER => (
            &[
                KEYCARD_CHAOS_INSURGENCY,
                GUN_SHOTGUN,
                GUN_REVOLVER,
                MEDKIT,
                PAINKILLERS,
                ARMOR_COMBAT,
            ],
            &[(AMMO_44CAL, 24), (AMMO_12GAUGE, 49)],
        ),
        role::CHAOS_REPRESSOR => (
            &[
                KEYCARD_CHAOS_INSURGENCY,
                GUN_LOGICER,
                MEDKIT,
                ADRENALINE,
                ARMOR_HEAVY,
            ],
            &[(AMMO_762, 200)],
        ),
        _ => (&[], &[]),
    }
}

#[derive(Deserialize)]
struct RawItems {
    items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawItem {
    item_type: i32,
    script: String,
    category: i32,
    #[serde(default)]
    tier_flags: u32,
    #[serde(default)]
    keycard_details: Option<Vec<RawDetail>>,
    #[serde(default)]
    fields: HashMap<String, serde_json::Value>,
    #[serde(default)]
    radio_ranges: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    armor_ammo_limits: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    armor_category_limits: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    heal_curve: Option<sl_mapgen::data::AnimationCurveData>,
    #[serde(default)]
    throwable: Option<crate::grenades::RawConfig>,
    #[serde(default)]
    throw_torque: Option<DropTorque>,
    /// The `PickupDropModel`.
    #[serde(default)]
    pickup: Option<RawDetail>,
}

#[derive(Deserialize)]
struct RawDetail {
    script: String,
    #[serde(default)]
    fields: HashMap<String, serde_json::Value>,
    #[serde(default)]
    collision_sounds: Option<Vec<CollisionSound>>,
    /// `NametagDetail`'s `KeycardWordsCollection` references (`items.py`).
    #[serde(default)]
    nametag: Option<RawNametag>,
}

#[derive(Clone, Debug, Deserialize)]
struct CollisionSound {
    min_speed_squared: f32,
    range: f32,
}

#[derive(Deserialize)]
struct RawNametag {
    #[serde(default)]
    prefix: Option<RawWords>,
    #[serde(default)]
    role_prefixes: Vec<RawRolePrefix>,
    #[serde(default)]
    people: Option<RawWords>,
    #[serde(default)]
    scp914: Option<RawWords>,
}

#[derive(Deserialize)]
struct RawRolePrefix {
    #[serde(default)]
    roles: Vec<i32>,
    #[serde(default)]
    prefix: Option<RawWords>,
}

#[derive(Deserialize)]
struct RawWords {
    #[serde(default)]
    words: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DropTorque {
    random_torque_a: crate::grenades::Axes,
    random_torque_b: crate::grenades::Axes,
}

/// `KeycardLevels.AdminLevels`.
const ADMIN_LEVELS: [u16; 4] = [0, 1 | 4, 2, 8];

/// `KeycardLevels.Permissions`.
pub fn level_permissions(containment: i64, armory: i64, admin: i64) -> u16 {
    let mut flags = 0u16;
    for i in 0..containment.clamp(0, 3) {
        flags |= 16 << i;
    }
    for j in 0..armory.clamp(0, 3) {
        flags |= 128 << j;
    }
    for k in 0..admin.clamp(0, 3) {
        flags |= ADMIN_LEVELS[k as usize + 1];
    }
    flags
}

/// Item facts the server needs: categories and keycard permissions (`items.json`).
#[derive(Clone, Debug, Default)]
pub struct ItemData {
    tiers: HashMap<i32, u32>,
    /// `ItemBase.Rarity` (`ItemRarity` value) per item.
    rarities: HashMap<i32, i32>,
    collision_sounds: HashMap<i32, Vec<CollisionSound>>,
    consumables: HashSet<i32>,
    /// Items whose prefab has a `UsableItem` component (`items.json` scripts).
    usable_items: HashSet<i32>,
    /// Keys whose emulated input has a server-side effect, from the prefab's components.
    key_actions: HashMap<i32, Vec<Descriptor>>,
    pub categories: HashMap<i32, i32>,
    pub keycard_details: HashMap<i32, Vec<String>>,
    /// `KeycardItem._allowInspect` from each item prefab.
    pub keycard_inspect_allowed: HashSet<i32>,
    /// KeycardItem.OpenDoorsOnThrow (false unless extracted).
    keycard_throw_open: HashSet<i32>,
    /// `NametagDetail` word lists of each keycard.
    pub keycard_nametags: HashMap<i32, crate::keycards::Nametag>,
    pub card_variant_counts: HashMap<i32, (usize, usize)>,
    pub radio_idle_costs: Vec<f32>,
    radio_talking_costs: Vec<f32>,
    pub armor_ammo_limits: HashMap<i32, HashMap<i32, i32>>,
    pub armor_category_limits: HashMap<i32, HashMap<i32, i32>>,
    pub medicines: HashMap<i32, crate::medicines::Config>,
    grenades: HashMap<i32, crate::grenades::RawConfig>,
    throwable_items: HashSet<i32>,
    drop_torques: HashMap<i32, DropTorque>,
    /// `PredefinedPermsDetail` of each keycard.
    pub keycard_permissions: HashMap<i32, u16>,
    /// `SingleUseKeycardItem` fields of the one-use keycards.
    pub single_use_keycards: HashMap<i32, SingleUseKeycard>,
    /// `ItemCategory.Ammo` items (they do not take inventory slots).
    pub ammo: Vec<i32>,
    /// `BodyArmor`: helmet and vest efficacy.
    pub armor: HashMap<i32, (i32, i32)>,
    /// `BodyArmor`: `_staminaUseMultiplier`, `_movementSpeedMultiplier` and
    /// `CivilianClassDownsidesMultiplier`.
    pub armor_mobility: HashMap<i32, ArmorMobility>,
    pub firearms: FirearmTemplates,
    pub microhid: Option<MicroHidTemplate>,
    pub jailbird: Option<JailbirdTemplate>,
    pub marshmallow: Option<MarshmallowTemplate>,
    pub scp1509: Option<Scp1509Template>,
    /// `AmmoPickup.SavedAmmo` of each ammo type's `PickupDropModel`: what `AmmoItem.OnAdded`
    /// adds when the item is given without a pickup.
    pub ammo_drop_amounts: HashMap<i32, u16>,
    /// `AmmoPickup.MaxAmmo` (`_maxDisplayedValue`) of each ammo type's drop model.
    pub ammo_pickup_max: HashMap<i32, u16>,
    pub ammo_unit_prices: HashMap<i32, i32>,
    /// `Scp1576Item.UseTime` from the item template.
    pub scp1576_use_time: f64,
    /// `Scp268.UseTime` and `Scp268.MaxCancellableTime` from the item template.
    pub scp268_use_time: f64,
    pub scp268_cancel_time: f64,
    /// `Scp330Bag.UseTime` from the item template.
    pub scp330_use_time: Option<f64>,
    /// `Scp1344Item.UseTime` from the item template.
    pub scp1344_use_time: Option<f64>,
    pub(crate) jar_settings: HashMap<i32, std::sync::Arc<crate::scp244::Settings>>,
}

/// `SingleUseKeycardItem` fields from the item prefab.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SingleUseKeycard {
    /// `_timeToDestroy`.
    pub time_to_destroy: f32,
    /// `_singleUsePermissions`.
    pub permissions: u16,
    /// `_allowClosingDoors`.
    pub allow_closing_doors: bool,
}

/// What a worn `BodyArmor` does to its wearer's movement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmorMobility {
    pub stamina_use: f32,
    pub movement_speed: f32,
    pub civilian_downsides: f32,
}

impl ArmorMobility {
    /// `ProcessMultiplier`: Class-D and scientists get the downside scaled.
    fn process(&self, f: f32, civilian: bool) -> f32 {
        if civilian {
            (f - 1.0) * self.civilian_downsides + 1.0
        } else {
            f
        }
    }

    /// `StaminaUsageMultiplier` and `MovementSpeedMultiplier` for a wearer of `team`.
    pub fn multipliers(&self, team: u8) -> (f32, f32) {
        let civilian =
            team == crate::roles::team::CLASS_D || team == crate::roles::team::SCIENTISTS;
        (
            self.process(self.stamina_use, civilian),
            self.process(self.movement_speed, civilian),
        )
    }
}

impl ItemData {
    pub fn is_consumable(&self, item_type: i32) -> bool {
        self.consumables.contains(&item_type)
    }

    /// `UsableItem.PopulateDummyActions`: every equipped usable exposes Start and Cancel,
    /// except `Scp330Bag`, which overrides the provider with its candy actions.
    pub fn is_usable(&self, item_type: i32) -> bool {
        self.usable_items.contains(&item_type)
    }

    /// `AutosyncItem`/`SubroutineBase` key listeners of an item prefab, in component order.
    pub fn dummy_key_actions(&self, item_type: i32) -> &[Descriptor] {
        self.key_actions.get(&item_type).map_or(&[], Vec::as_slice)
    }

    pub fn parse(items_json: &str) -> serde_json::Result<Self> {
        let raw: RawItems = serde_json::from_str(items_json)?;
        let raw_doc: serde_json::Value = serde_json::from_str(items_json)?;
        let raw_by_type: HashMap<i32, &serde_json::Value> = raw_doc["items"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| Some((v["item_type"].as_i64()? as i32, v)))
                    .collect()
            })
            .unwrap_or_default();
        let mut data = ItemData::default();
        for i in raw.items {
            data.tiers.insert(i.item_type, i.tier_flags);
            if let Some(rarity) = i.fields.get("Rarity").and_then(|v| v.as_i64()) {
                data.rarities.insert(i.item_type, rarity as i32);
            }
            if let Some(pickup) = &i.pickup {
                if let Some(sounds) = &pickup.collision_sounds {
                    data.collision_sounds.insert(i.item_type, sounds.clone());
                } else if pickup.fields.contains_key("_soundsOverVelocity") {
                    // Legacy exports retained the empty arrays but omitted the sound entries.
                    data.collision_sounds.insert(i.item_type, Vec::new());
                }
            }
            if let Some(torque) = i.throw_torque {
                data.drop_torques.insert(i.item_type, torque);
            }
            if let Some(full) = raw_by_type.get(&i.item_type) {
                match i.item_type {
                    item::MICRO_HID => data.microhid = MicroHidTemplate::parse(full),
                    item::JAILBIRD => data.jailbird = JailbirdTemplate::parse(full),
                    item::MARSHMALLOW => data.marshmallow = MarshmallowTemplate::parse(full),
                    item::SCP1509 => data.scp1509 = Scp1509Template::parse(full),
                    _ => {}
                }
            }
            // `UsableItem` subclasses from the extracted prefabs. `Scp330Bag` overrides
            // `PopulateDummyActions`, so it is listed separately in the dummy catalogue.
            if i.script.starts_with("InventorySystem.Items.Usables.")
                && i.script != "InventorySystem.Items.Usables.Scp330.Scp330Bag"
            {
                data.usable_items.insert(i.item_type);
            }
            // `Inventory.PopulateDummyActions` walks `GetComponentsInChildren`: the root item
            // first, then its subcomponents, with a firearm's modules under `firearm`.
            let mut scripts = vec![i.script.clone()];
            if let Some(value) = raw_by_type.get(&i.item_type) {
                for field in ["subcomponents", "firearm"] {
                    let components = if field == "firearm" {
                        value["firearm"]["subcomponents"].as_array()
                    } else {
                        value[field].as_array()
                    };
                    if let Some(components) = components {
                        scripts.extend(components.iter().filter_map(|c| {
                            c.get("script").and_then(|s| s.as_str()).map(str::to_owned)
                        }));
                    }
                }
            }
            data.key_actions
                .insert(i.item_type, dummy_keys::for_item_scripts(&scripts));
            // These installed SCP-item classes directly derive from Consumable in Assembly-CSharp.
            if matches!(
                i.script.as_str(),
                "InventorySystem.Items.Usables.AntiScp207"
                    | "InventorySystem.Items.Usables.Scp021J"
                    | "InventorySystem.Items.Usables.Scp207"
                    | "InventorySystem.Items.Usables.Scp1853Item"
                    | "InventorySystem.Items.Usables.Scp500"
            ) {
                data.consumables.insert(i.item_type);
            }
            if let Some(config) = i.throwable {
                data.throwable_items.insert(i.item_type);
                data.grenades.insert(i.item_type, config);
            }
            if i.script == "InventorySystem.Items.Usables.Scp1576.Scp1576Item"
                && let Some(use_time) = i.fields.get("UseTime").and_then(|v| v.as_f64())
            {
                data.scp1576_use_time = use_time;
            }
            if i.script == "InventorySystem.Items.Usables.Scp268" {
                if let Some(use_time) = i.fields.get("UseTime").and_then(|v| v.as_f64()) {
                    data.scp268_use_time = use_time;
                }
                if let Some(cancel_time) =
                    i.fields.get("MaxCancellableTime").and_then(|v| v.as_f64())
                {
                    data.scp268_cancel_time = cancel_time;
                }
            }
            if i.item_type == item::SCP330 {
                data.scp330_use_time = i.fields.get("UseTime").and_then(|v| v.as_f64());
            }
            if i.item_type == item::SCP1344 {
                data.scp1344_use_time = i.fields.get("UseTime").and_then(|v| v.as_f64());
            }
            if crate::scp244::is_jar(i.item_type)
                && let (Some(pickup), Some(use_time), Some(cancel_time)) = (
                    &i.pickup,
                    i.fields.get("UseTime").and_then(|v| v.as_f64()),
                    i.fields.get("MaxCancellableTime").and_then(|v| v.as_f64()),
                )
                && let Ok(jar) =
                    serde_json::from_value::<crate::scp244::Settings>(json!(pickup.fields))
            {
                data.jar_settings
                    .insert(i.item_type, std::sync::Arc::new(jar));
                data.medicines.insert(
                    i.item_type,
                    crate::medicines::Config {
                        use_time,
                        activation: use_time,
                        cancel_time,
                        instant_heal: 0.0,
                        ahp: 0.0,
                        curve: None,
                        regen_duration: 0.0,
                        regen_health: 0.0,
                    },
                );
            }
            if let (
                Some((instant_heal, ahp, regen)),
                Some(use_time),
                Some(activation),
                Some(cancel_time),
            ) = (
                medicine_effects(i.item_type),
                i.fields.get("UseTime").and_then(|v| v.as_f64()),
                i.fields.get("_activationTime").and_then(|v| v.as_f64()),
                i.fields.get("MaxCancellableTime").and_then(|v| v.as_f64()),
            ) {
                let (regen_duration, regen_health) = regen.unwrap_or((0.0, 0.0));
                data.medicines.insert(
                    i.item_type,
                    crate::medicines::Config {
                        use_time,
                        activation,
                        cancel_time,
                        instant_heal,
                        ahp,
                        curve: i.heal_curve.clone().filter(|_| regen.is_some()),
                        regen_duration,
                        regen_health,
                    },
                );
            }
            if let Some(limits) = i.armor_ammo_limits {
                data.armor_ammo_limits.insert(
                    i.item_type,
                    limits
                        .iter()
                        .filter_map(|l| {
                            Some((l["AmmoType"].as_i64()? as i32, l["Limit"].as_i64()? as i32))
                        })
                        .collect(),
                );
            }
            if let Some(limits) = i.armor_category_limits {
                data.armor_category_limits.insert(
                    i.item_type,
                    limits
                        .iter()
                        .filter_map(|l| {
                            Some((l["Category"].as_i64()? as i32, l["Limit"].as_i64()? as i32))
                        })
                        .collect(),
                );
            }
            if let Some(ranges) = i.radio_ranges {
                data.radio_idle_costs = ranges
                    .iter()
                    .map(|r| r["MinuteCostWhenIdle"].as_f64().unwrap_or(0.0) as f32)
                    .collect();
                data.radio_talking_costs = ranges
                    .iter()
                    .map(|r| r["MinuteCostWhenTalking"].as_f64().unwrap_or(0.0) as f32)
                    .collect();
            }
            data.categories.insert(i.item_type, i.category);
            if i.category == category::KEYCARD {
                if i.fields
                    .get("_allowInspect")
                    .and_then(|v| v.as_i64())
                    .is_some_and(|v| v != 0)
                {
                    data.keycard_inspect_allowed.insert(i.item_type);
                }
                let mut counts = (1, 1);
                for d in i.keycard_details.iter().flatten() {
                    if let Some(n) = d.fields.get("variant_count").and_then(|v| v.as_u64()) {
                        counts.0 = n.max(1) as usize;
                    }
                    if let Some(n) = d.fields.get("rank_count").and_then(|v| v.as_u64()) {
                        counts.1 = n.max(1) as usize;
                    }
                }
                data.card_variant_counts.insert(i.item_type, counts);
                data.keycard_details.insert(
                    i.item_type,
                    i.keycard_details
                        .iter()
                        .flatten()
                        .map(|d| d.script.clone())
                        .collect(),
                );
                if let Some(tag) = i
                    .keycard_details
                    .iter()
                    .flatten()
                    .find_map(|d| d.nametag.as_ref())
                {
                    let words = |words: Option<&RawWords>| {
                        words.map(|w| w.words.clone()).unwrap_or_default()
                    };
                    data.keycard_nametags.insert(
                        i.item_type,
                        crate::keycards::Nametag {
                            fallback_prefix: words(tag.prefix.as_ref()),
                            role_prefixes: tag
                                .role_prefixes
                                .iter()
                                .map(|r| (r.roles.clone(), words(r.prefix.as_ref())))
                                .collect(),
                            people: words(tag.people.as_ref()),
                            scp914: words(tag.scp914.as_ref()),
                            // Unity serializes bools as 0/1 integers (`as_bool` is false).
                            customizable: i
                                .fields
                                .get("<Customizable>k__BackingField")
                                .and_then(|v| v.as_u64())
                                .is_some_and(|v| v != 0),
                        },
                    );
                }
            }
            if i.category == category::AMMO {
                data.ammo.push(i.item_type);
                if let Some(n) = i
                    .pickup
                    .as_ref()
                    .and_then(|p| p.fields.get("SavedAmmo"))
                    .and_then(|v| v.as_u64())
                {
                    data.ammo_drop_amounts
                        .insert(i.item_type, u16::try_from(n).unwrap_or(u16::MAX));
                }
                if let Some(n) = i
                    .pickup
                    .as_ref()
                    .and_then(|p| p.fields.get("_maxDisplayedValue"))
                    .and_then(|v| v.as_u64())
                {
                    data.ammo_pickup_max
                        .insert(i.item_type, u16::try_from(n).unwrap_or(u16::MAX));
                }
                if let Some(n) = i.fields.get("UnitPrice").and_then(|v| v.as_i64()) {
                    data.ammo_unit_prices.insert(i.item_type, n as i32);
                }
            }
            if let (Some(h), Some(v)) = (
                i.fields.get("HelmetEfficacy").and_then(|v| v.as_i64()),
                i.fields.get("VestEfficacy").and_then(|v| v.as_i64()),
            ) {
                data.armor.insert(i.item_type, (h as i32, v as i32));
                let field =
                    |k: &str| i.fields.get(k).and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
                data.armor_mobility.insert(
                    i.item_type,
                    ArmorMobility {
                        stamina_use: field("_staminaUseMultiplier"),
                        movement_speed: field("_movementSpeedMultiplier"),
                        civilian_downsides: field("CivilianClassDownsidesMultiplier"),
                    },
                );
            }
            if i.script.starts_with("InventorySystem.Items.Keycards.")
                && i.fields.get("<OpenDoorsOnThrow>k__BackingField").is_some_and(|value| {
                    value.as_bool() == Some(true) || value.as_i64() == Some(1)
                })
            {
                data.keycard_throw_open.insert(i.item_type);
            }
            for d in i.keycard_details.iter().flatten() {
                if d.script.ends_with("PredefinedPermsDetail") {
                    let level = |k: &str| d.fields.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
                    data.keycard_permissions.insert(
                        i.item_type,
                        level_permissions(
                            level("_containmentLevel"),
                            level("_armoryLevel"),
                            level("_adminLevel"),
                        ),
                    );
                }
            }
            if i.script == "InventorySystem.Items.Keycards.SingleUseKeycardItem" {
                let permissions = i
                    .fields
                    .get("_singleUsePermissions")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| u16::try_from(v).ok())
                    .unwrap_or(0);
                let time_to_destroy = i
                    .fields
                    .get("_timeToDestroy")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32;
                // Unity serializes bools as 0/1 integers (`as_bool` is false).
                let allow_closing_doors = i
                    .fields
                    .get("_allowClosingDoors")
                    .and_then(|v| v.as_u64())
                    .is_some_and(|v| v != 0);
                if permissions != 0 && time_to_destroy > 0.0 {
                    data.single_use_keycards.insert(
                        i.item_type,
                        SingleUseKeycard {
                            time_to_destroy,
                            permissions,
                            allow_closing_doors,
                        },
                    );
                }
            }
        }
        data.firearms = FirearmTemplates::parse(items_json)?;
        Ok(data)
    }
}

#[derive(Debug, Clone, Copy)]
struct CarriedEntry {
    serial: u16,
    item_type: i32,
    generation: u64,
}

impl CarriedEntry {
    fn new(serial: u16, item_type: i32) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT
            .try_update(Relaxed, Relaxed, |value| value.checked_add(1))
            .expect("inventory generation space exhausted");
        Self {
            serial,
            item_type,
            generation,
        }
    }
}

#[derive(Debug, Default, Clone)]
struct PlayerInventory {
    /// (serial, item type), in `UserInventory.Items` dictionary slot order.
    items: Vec<(u16, i32)>,
    /// The dictionary's entry array: `None` marks a slot on the free list. Keeping the backing
    /// array separate from `items` lets a removed slot be reused before a new one is appended,
    /// exactly as .NET `Dictionary` does, without invalidating the compact view's indices.
    slots: Vec<Option<CarriedEntry>>,
    /// Free dictionary slots, in the LIFO order of .NET `Dictionary`'s free list.
    free_slots: Vec<usize>,
    ammo: Vec<(i32, u16)>,
    current: u16,
    owner_context: OwnerContext,
}

impl PlayerInventory {
    /// Test fixtures may build `items` directly; derive the backing array from it once.
    fn sync_slots(&mut self) {
        if self.slots.len() < self.items.len() {
            self.slots = self
                .items
                .iter()
                .map(|&(s, t)| Some(CarriedEntry::new(s, t)))
                .collect();
            self.free_slots.clear();
        }
    }

    fn refresh_items(&mut self) {
        self.items = self
            .slots
            .iter()
            .flatten()
            .map(|entry| (entry.serial, entry.item_type))
            .collect();
    }

    /// `UserInventory.Items[serial] = item`: a removed slot is reused before a new one is
    /// appended, exactly as .NET `Dictionary` does. This matters for the RA dummy catalogue,
    /// which enumerates the dictionary to build the item groups in order.
    fn insert_item(&mut self, serial: u16, item_type: i32) {
        self.sync_slots();
        let slot = self.free_slots.pop().unwrap_or(self.slots.len());
        if slot >= self.slots.len() {
            self.slots.resize(slot + 1, None);
        }
        self.slots[slot] = Some(CarriedEntry::new(serial, item_type));
        self.refresh_items();
    }

    /// `UserInventory.Items.Remove(serial)`: keep the freed slot for the next insertion.
    fn remove_item(&mut self, serial: u16) -> bool {
        self.sync_slots();
        let Some(slot) = self
            .slots
            .iter()
            .position(|entry| entry.is_some_and(|item| item.serial == serial))
        else {
            return false;
        };
        self.slots[slot] = None;
        self.free_slots.push(slot);
        self.refresh_items();
        true
    }

    /// A full reset (`ServerGrantLoadout(reset: true)`, `strip`) starts a fresh dictionary:
    /// the role's loadout is added in its definition order, without reusing the old free list.
    fn clear_items(&mut self) {
        self.slots.clear();
        self.free_slots.clear();
        self.items.clear();
    }
}

impl AmmoBank for PlayerInventory {
    fn ammo(&self, item_type: i32) -> u16 {
        self.ammo
            .iter()
            .find(|(t, _)| *t == item_type)
            .map_or(0, |(_, n)| *n)
    }

    /// `ServerAddAmmo` (ammo at 0 leaves the list).
    fn add_ammo(&mut self, item_type: i32, delta: i32) {
        let current = self.ammo(item_type) as i32;
        let new = (current + delta).clamp(0, u16::MAX as i32) as u16;
        self.ammo.retain(|(t, _)| *t != item_type);
        if new > 0 {
            self.ammo.push((item_type, new));
        }
    }
}

/// Something a firearm asked for, with the item it is about.
#[derive(Clone, Debug)]
pub struct Outgoing {
    pub owner: ConnectionId,
    pub serial: u16,
    pub item_type: i32,
    pub effect: Effect,
}

/// Plugin-facing inventory event kinds recorded in `Inventories` and drained
/// by `Session` (which owns player incarnation identity).
pub mod item_event {
    pub const SOURCE_SEARCH: i32 = 0;
    pub const SOURCE_LOCKER: i32 = 1;
    pub const SOURCE_SCP914: i32 = 2;
    pub const SOURCE_ESCAPE_RECLAIM: i32 = 3;
    pub const DROP_VOLUNTARY: i32 = 0;
    pub const DROP_THROWN: i32 = 1;
    pub const DROP_DEATH: i32 = 2;
    pub const DROP_DISARMED: i32 = 3;
    pub const DROP_ADMIN_DISARM: i32 = 4;
    pub const DROP_ROLE_CHANGE: i32 = 5;
    pub const DROP_ARMOR_SWAP: i32 = 6;
    pub const DROP_CAPACITY: i32 = 7;
    pub const DROP_SCP914: i32 = 8;
    pub const DROP_OTHER: i32 = 9;
    pub const REMOVED_CONSUMED: i32 = 0;
    pub const REMOVED_ADMIN: i32 = 1;
    pub const REMOVED_STRIP: i32 = 2;
    pub const REMOVED_LOADOUT_RESET: i32 = 3;
    pub const REMOVED_CUSTOM_DESTROY: i32 = 4;
}

pub(crate) enum PendingItemEvent {
    PickedUp {
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        pickup_net_id: u32,
        from_locker: bool,
        source: i32,
    },
    Dropped {
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        pickup_net_id: u32,
        reason: i32,
    },
    Selected {
        conn: ConnectionId,
        previous_serial: u16,
        previous_type: i32,
        serial: u16,
        item_type: i32,
    },
    Removed {
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        cause: i32,
    },
    AttachmentChanged {
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        old_code: u32,
        new_code: u32,
    },
    RadioToggled {
        conn: ConnectionId,
        serial: u16,
        enabled: bool,
        range: i32,
    },
}

pub struct Inventories {
    data: ItemData,
    /// Diagnostic-only projection of the game's loaded item keys. Categories
    /// retain every template for gameplay, independent of the console roster.
    item_list_catalog: Option<Vec<i32>>,
    serial: u16,
    /// Serials held by live pickups on the ground. The allocator must skip these across wrap
    /// just like carried items and custom instances.
    pickup_serials: HashSet<u16>,
    players: HashMap<ConnectionId, PlayerInventory>,
    pub firearms: Firearms,
    pub microhids: MicroHids,
    pub jailbirds: Jailbirds,
    pub marshmallows: Marshmallows,
    pub scp1509s: Scp1509s,
    /// SCP-1576's server horn phase while carried, keyed by item serial.
    scp1576_horns: HashMap<u16, crate::scp1576::Horn>,
    /// Custom item definitions and instances (see `crate::custom_items`).
    pub custom_items: crate::custom_items::CustomItems,
    /// `AttachmentsServerHandler.PlayerPreferences`: attachment codes by weapon.
    preferences: HashMap<ConnectionId, HashMap<i32, u32>>,
    /// Firearm effects waiting to be sent.
    outbox: Vec<Outgoing>,
    /// The time of the last update.
    last_now: f64,
    card_states: HashMap<u16, (u16, Vec<u8>)>,
    /// `SingleUseKeycardItem._destroyed` serials and their remaining `AlwaysUpdate` time.
    single_use: HashMap<u16, f32>,
    /// `KeycardItem.StartInspectTimes`, indexed by item serial.
    card_inspections: HashMap<u16, (i32, f64)>,
    chaos_snakes: BTreeMap<u16, crate::keycards::snake::DisplayState>,
    item_messages: Vec<Vec<u8>>,
    radios: HashMap<u16, crate::item_states::RadioState>,
    radio_sent: HashMap<ConnectionId, Vec<u8>>,
    depleted_world_radios: Vec<u16>,
    lights: HashMap<u16, bool>,
    coin_flips: HashMap<u16, f64>,
    dirty_capacity: std::collections::HashSet<ConnectionId>,
    armor_sent: HashMap<ConnectionId, Vec<u8>>,
    use_locks: HashMap<u16, bool>,
    candy_bags: HashMap<u16, Vec<Candy>>,
    scp1344_wearers: HashSet<ConnectionId>,
    scp268_wearers: HashSet<ConnectionId>,
    blocked_equips: HashSet<u16>,
    /// `IAcquisitionConfirmationTrigger.AcquisitionAlreadyReceived`: serials whose acquisition
    /// the owner already confirmed (`CmdConfirmAcquisition` acts at most once per item).
    acquisition_confirmed: HashSet<u16>,
    /// Marshmallow serials whose `OnAdded` must call `ServerSelectItem` on the next update, when
    /// the players and world needed to sync the selection are available.
    pending_auto_select: Vec<(ConnectionId, u16)>,
    /// Reused scratch for `update_with_contexts`: the sorted firearm serials, the held firearm
    /// list, the transmitting-radio set and a rebuilt serial-owner index, so the per-tick update
    /// does not allocate them fresh or rescan every inventory for each serial.
    update_serials: Vec<u16>,
    update_held: Vec<(ConnectionId, u16, i32)>,
    update_transmitting: HashSet<ConnectionId>,
    update_owner: HashMap<u16, ConnectionId>,
    /// Reused effects scratch for `update_with_contexts`, drained in place after each `push`.
    update_effects: Vec<crate::firearms::Effect>,
    /// `ServerConfigSynchronizer` limits (`limit_category_*`, `limit_ammo*`): the configured
    /// base per category and ammo type, replacing the standard limits when set.
    config_limits: ConfigLimits,
    /// `TapeItem` uses pending the session's flamingo spawner decision.
    tape_requests: Vec<(ConnectionId, u16)>,
    /// `TapeItem._using` serials and their remaining `EquipUpdate` destroy time.
    tape_uses: HashMap<u16, f32>,
    /// `NicknameSync.DisplayName` per player, for `NametagDetail`'s `WriteNewItem`
    /// (`KeycardDetailSynchronizer.ServerProcessItem`). Mirrored from the session whenever the
    /// name changes, because a keycard's payload is baked when the item is added.
    card_owners: HashMap<ConnectionId, String>,
    /// `RoleTypeId` per player, for the `NametagDetail._roleBasedPrefixes` lookup.
    card_roles: HashMap<ConnectionId, i8>,
    /// Inventory changes awaiting Session dispatch to plugins.
    pub(crate) pending_item_events: Vec<PendingItemEvent>,
    /// Item-use lifecycle records awaiting Session dispatch (phase: 0 started,
    /// 1 activated, 2 completed, 3 cancelled).
    pub(crate) pending_item_uses: Vec<PendingItemUse>,
}

pub(crate) struct PendingItemUse {
    pub phase: i32,
    pub incarnation: u64,
    pub custom: Option<Box<sl_plugin_api::ConsumedCustomItem>>,
    pub conn: ConnectionId,
    pub serial: u16,
    pub item_type: i32,
}

/// The configured inventory limits (`InventoryLimits.GetCategoryLimit`/`GetAmmoLimit` read
/// them from `ServerConfigSynchronizer`). `None` entries use the standard limits.
#[derive(Clone, Debug, Default)]
pub struct ConfigLimits {
    /// By `ItemCategory` value.
    pub categories: HashMap<i32, i8>,
    /// By ammo `ItemType` value; 0 means unlimited (`ushort.MaxValue`).
    pub ammo: HashMap<i32, u16>,
}

impl Inventories {
    /// `ItemBase._itemFlags` (`ItemFlags` bits) from the extracted item database
    /// (0 for unknown items). 15.0 replaced `ItemTierFlags` with `ItemFlags`.
    pub fn tier_flags(&self, item_type: i32) -> u32 {
        self.data
            .tiers
            .get(&item_type)
            .copied()
            .unwrap_or(COMMON_TIER)
    }

    /// `ItemBase.Rarity` (`ItemRarity`: Common=0, Rare=1, Unique=2; 0 for unknown items).
    pub fn rarity(&self, item_type: i32) -> i32 {
        self.data.rarities.get(&item_type).copied().unwrap_or(0)
    }

    pub fn new(data: ItemData) -> Self {
        let firearms = Firearms::new(data.firearms.clone());
        let microhids = MicroHids::new(data.microhid.clone());
        let jailbirds = Jailbirds::new(data.jailbird.clone());
        let marshmallows = Marshmallows::new(data.marshmallow);
        let scp1509s = Scp1509s::new(data.scp1509.clone());
        Self {
            data,
            item_list_catalog: None,
            serial: 0,
            pickup_serials: HashSet::new(),
            players: HashMap::new(),
            firearms,
            microhids,
            jailbirds,
            marshmallows,
            scp1509s,
            scp1576_horns: HashMap::new(),
            custom_items: crate::custom_items::CustomItems::default(),
            preferences: HashMap::new(),
            outbox: Vec::new(),
            last_now: 0.0,
            card_states: HashMap::new(),
            single_use: HashMap::new(),
            card_inspections: HashMap::new(),
            chaos_snakes: BTreeMap::new(),
            item_messages: Vec::new(),
            radios: HashMap::new(),
            radio_sent: HashMap::new(),
            depleted_world_radios: Vec::new(),
            lights: HashMap::new(),
            coin_flips: HashMap::new(),
            dirty_capacity: Default::default(),
            armor_sent: Default::default(),
            use_locks: Default::default(),
            candy_bags: HashMap::new(),
            scp1344_wearers: HashSet::new(),
            scp268_wearers: HashSet::new(),
            blocked_equips: HashSet::new(),
            acquisition_confirmed: HashSet::new(),
            pending_auto_select: Vec::new(),
            update_serials: Vec::new(),
            update_held: Vec::new(),
            update_transmitting: HashSet::new(),
            update_owner: HashMap::new(),
            update_effects: Vec::new(),
            config_limits: ConfigLimits::default(),
            tape_requests: Vec::new(),
            tape_uses: HashMap::new(),
            card_owners: HashMap::new(),
            card_roles: HashMap::new(),
            pending_item_events: Vec::new(),
            pending_item_uses: Vec::new(),
        }
    }

    /// `NicknameSync.DisplayName` and `RoleTypeId`, as `NametagDetail.WriteNewItem` reads them.
    pub fn set_card_owner(&mut self, conn: ConnectionId, name: Option<String>, role: i8) {
        self.card_roles.insert(conn, role);
        match name {
            Some(name) => self.card_owners.insert(conn, name),
            None => self.card_owners.remove(&conn),
        };
    }

    /// `ServerConfigSynchronizer.RefreshCategoryLimits`/`RefreshAmmoLimits`: the configured
    /// limits replace the standard ones for every player at once.
    pub fn set_config_limits(&mut self, limits: ConfigLimits) {
        self.config_limits = limits;
    }

    /// `TapeItem` uses waiting for the session's flamingo spawner decision.
    pub fn take_tape_requests(&mut self) -> Vec<(ConnectionId, u16)> {
        std::mem::take(&mut self.tape_requests)
    }

    /// `TapeItem.ServerProcessCmd`: the first command marks the tape as being used; another
    /// command while `_using` is ignored.
    pub(crate) fn begin_tape_use(&mut self, serial: u16) -> bool {
        if self.tape_uses.contains_key(&serial) {
            return false;
        }
        self.tape_uses.insert(serial, 7.6);
        true
    }

    /// `TapeItem.EquipUpdate`: the destroy timer runs while the tape is equipped; at zero the
    /// tape leaves the inventory through `ServerRemoveItem`. A holstered tape keeps its timer.
    pub fn expire_tape_uses(
        &mut self,
        dt: f32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let held: HashSet<u16> = self
            .players
            .values()
            .filter_map(|p| (p.current != 0).then_some(p.current))
            .collect();
        let mut remove = Vec::new();
        for (&serial, remaining) in &mut self.tape_uses {
            if held.contains(&serial) {
                *remaining -= dt.max(0.0);
                if *remaining <= 0.0 {
                    remove.push(serial);
                }
            }
        }
        for serial in remove {
            let Some(conn) = self.owner_of(serial) else {
                self.tape_uses.remove(&serial);
                continue;
            };
            self.consume(conn, serial, players, world, server, now);
        }
    }

    /// `AmmoPickup.SavedAmmo` of an ammo type's drop model (0 when unknown).
    pub fn ammo_drop_amount(&self, item_type: i32) -> u16 {
        self.data
            .ammo_drop_amounts
            .get(&item_type)
            .copied()
            .unwrap_or(0)
    }
    /// `AmmoPickup.MaxAmmo` of an ammo type's drop model (0 when unknown).
    pub fn ammo_pickup_max(&self, item_type: i32) -> u16 {
        self.data
            .ammo_pickup_max
            .get(&item_type)
            .copied()
            .unwrap_or(0)
    }
    pub fn ammo_unit_price(&self, item_type: i32) -> i32 {
        self.data
            .ammo_unit_prices
            .get(&item_type)
            .copied()
            .unwrap_or(1)
            .max(1)
    }

    /// Every item type with a template, ascending, including inactive seasonal items.
    pub fn item_types(&self) -> Vec<i32> {
        let mut types: Vec<i32> = self.data.categories.keys().copied().collect();
        types.sort_unstable();
        types
    }

    /// Install the sorted `InventoryItemLoader.AvailableItems` keys reported
    /// by `itemlist`, without filtering the templates used for gameplay.
    pub fn set_item_list_catalog(&mut self, sorted_item_types: Vec<i32>) {
        self.item_list_catalog = Some(sorted_item_types);
    }

    pub(crate) fn listed_item_types(&self) -> Vec<i32> {
        self.item_list_catalog
            .clone()
            .unwrap_or_else(|| self.item_types())
    }

    /// Firearm effects since the last call.
    pub fn take_outbox(&mut self) -> Vec<Outgoing> {
        std::mem::take(&mut self.outbox)
    }

    /// The marshmallow selections queued by `MarshmallowItem.OnAdded`.
    pub(crate) fn take_auto_selects(&mut self) -> Vec<(ConnectionId, u16)> {
        std::mem::take(&mut self.pending_auto_select)
    }

    pub(crate) fn push_effects(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        item_type: i32,
        effects: Vec<Effect>,
    ) {
        self.push_effects_iter(owner, serial, item_type, effects);
    }

    /// `push_effects` over any iterator; lets per-tick scratch buffers be drained in place.
    pub(crate) fn push_effects_iter(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        item_type: i32,
        effects: impl IntoIterator<Item = Effect>,
    ) {
        self.outbox
            .extend(effects.into_iter().map(|effect| Outgoing {
                owner,
                serial,
                item_type,
                effect,
            }));
    }

    /// The cached owner context with fresh `ReferenceHub` ids, for SCP-127 owner changes that
    /// happen outside the frame update (`give`, pickup, loadout setup, drop).
    fn scp127_owner_context(&self, conn: ConnectionId, players: &Players) -> OwnerContext {
        let mut ctx = self
            .players
            .get(&conn)
            .map_or_else(OwnerContext::default, |p| p.owner_context);
        ctx.conn = Some(conn);
        if let Some(handle) = players.get(conn) {
            ctx.net_id = handle.net_id;
            ctx.player_id = handle.player_id;
        }
        ctx
    }

    /// Updates the cached `OwnerContext` of `conn` (so `select_serial` applies `Scp1853` draw speed).
    pub fn set_owner_context(&mut self, conn: ConnectionId, ctx: OwnerContext) {
        if let Some(p) = self.players.get_mut(&conn) {
            p.owner_context = ctx;
        }
    }

    /// The item in hand: (serial, item type).
    pub fn current(&self, conn: ConnectionId) -> Option<(u16, i32)> {
        let p = self.players.get(&conn)?;
        p.items
            .iter()
            .copied()
            .find(|(s, _)| *s == p.current && p.current != 0)
    }

    /// Test hook: change the held item without running holster/equip rules. Not used by the game.
    #[doc(hidden)]
    pub fn force_select_for_test(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
    ) -> Option<(u16, i32)> {
        let (_, item_type) = *self
            .players
            .get(&conn)?
            .items
            .iter()
            .find(|(s, _)| *s == serial)?;
        self.set_current(conn, serial, item_type, players, world);
        Some((serial, item_type))
    }

    /// `AttachmentsServerHandler.ServerReceiveChangeRequest`: the held firearm only.
    pub fn on_workstation_attachment_change(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        requested: u32,
    ) -> bool {
        if self.current(conn).is_none_or(|(held, _)| held != serial) {
            return false;
        }
        let old_code = self.firearms.get(serial).map_or(0, |f| f.code);
        let mut effects = Vec::new();
        let Some(inv) = self.players.get_mut(&conn) else {
            return false;
        };
        let Some((item_type, code)) =
            self.firearms
                .apply_attachment_code_with_bank(serial, requested, inv, &mut effects)
        else {
            return false;
        };
        if code != old_code {
            self.pending_item_events
                .push(PendingItemEvent::AttachmentChanged {
                    conn,
                    serial,
                    item_type,
                    old_code,
                    new_code: code,
                });
        }
        self.preferences
            .entry(conn)
            .or_default()
            .insert(item_type, code);
        effects.insert(0, Effect::AttachmentCode(code));
        self.push_effects(conn, serial, item_type, effects);
        true
    }

    /// `ItemBase.AllowHolster`: checks active usable/throwable lock plus firearm, Micro-HID,
    /// Jailbird and tape-use holster locks.
    pub fn allow_holster(&self, serial: u16) -> bool {
        self.use_locks.get(&serial) != Some(&false)
            && !self.tape_uses.contains_key(&serial)
            && self.firearms.allow_holster(serial)
            && self.microhids.allow_holster(serial)
            && self.jailbirds.allow_holster(serial)
            && self.marshmallows.allow_holster(serial)
    }

    /// `ItemBase.AllowDropping`: an item that cannot be holstered can only be dropped when it is
    /// not equipped. Marshmallow's `ServerDropItem` still destroys it on role death/admin clears.
    /// `ParticleDisruptor.AllowDropping` and `MicroHIDItem.AllowDropping` are unconditional
    /// overrides, so those items drop even while firing.
    pub fn allow_dropping(&self, serial: u16) -> bool {
        if self.unconditional_drop(serial) {
            return true;
        }
        if self.allow_holster(serial) {
            return true;
        }
        self.owner_of(serial)
            .and_then(|conn| self.current(conn))
            .is_none_or(|(current, _)| current != serial)
    }

    fn unconditional_drop(&self, serial: u16) -> bool {
        self.microhids.get(serial).is_some()
            || self
                .firearms
                .get(serial)
                .is_some_and(|f| f.item_type == item::PARTICLE_DISRUPTOR)
    }

    /// `InteractionCoordinator.AnyBlocker` for a held marshmallow's `BlockedInteractions`. The
    /// blocker is added in `OnAdded` and removed in `OnRemoved`, so it applies to every held
    /// marshmallow, not only the equipped one.
    pub(crate) fn marshmallow_blocks(&self, conn: ConnectionId, flag: u8) -> bool {
        self.marshmallow_serials(conn)
            .iter()
            .any(|serial| self.marshmallows.get(*serial).is_some())
            && BLOCKED_INTERACTIONS & flag != 0
    }

    /// Every held marshmallow serial, because `Inventory.UpdateObserverItems` calls `AlwaysUpdate`
    /// on all owned items, not only on the equipped one.
    pub(crate) fn marshmallow_serials(&self, conn: ConnectionId) -> Vec<u16> {
        self.players
            .get(&conn)
            .map(|p| {
                p.items
                    .iter()
                    .filter(|(_, t)| *t == item::MARSHMALLOW)
                    .map(|(s, _)| *s)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The item's `AllowEquip` as represented by the implemented inventory states.
    pub(crate) fn dummy_can_equip(&self, serial: u16, item_type: i32) -> bool {
        !self.is_armor(item_type)
            && !self.is_ammo(item_type)
            && !self.blocked_equips.contains(&serial)
    }

    /// Whether the existing pickup path can release this item in its current state.
    pub(crate) fn dummy_can_drop(&self, serial: u16, item_type: i32) -> bool {
        let Some(category) = self.data.categories.get(&item_type).copied() else {
            return false;
        };
        !self.use_locks.contains_key(&serial)
            && (self.allow_holster(serial) || self.unconditional_drop(serial))
            && (category == category::ARMOR || self.is_supported_slot_item(item_type, category))
    }

    pub fn on_before_drop(&self, serial: u16, item_type: i32) -> DropAction {
        if self.firearms.is_firearm(item_type) {
            return self.firearms.on_before_drop(serial);
        }
        if item_type == item::JAILBIRD {
            return self.jailbirds.on_before_drop(serial);
        }
        // `MarshmallowItem.ServerDropItem`: always removed, never spawned as a pickup.
        if item_type == item::MARSHMALLOW {
            return DropAction::Destroy;
        }
        // `RagdollMover.ServerDropItem`: `ServerRemoveItem(ItemSerial, null); return null;`.
        // The client-only debug tool is consumed even on `ServerDropEverything`.
        if item_type == item::DEBUG_RAGDOLL_MOVER {
            return DropAction::Destroy;
        }
        // `SingleUseKeycardItem.ServerDropItem`: a used pass is removed instead of dropped.
        if self.single_use.contains_key(&serial) {
            return DropAction::Destroy;
        }
        DropAction::SpawnPickup
    }

    pub fn pickup_weight(&self, serial: u16, default_weight: Option<f32>) -> Option<f32> {
        self.firearms.weight_kg(serial).or(default_weight)
    }

    /// `CollisionDetectionPickup.GetRangeOfCollisionVelocity`. None is a different pickup class.
    pub(crate) fn pickup_sound_range(&self, item_type: i32, speed_squared: f32) -> Option<f32> {
        let sounds = self.data.collision_sounds.get(&item_type)?;
        Some(
            sounds
                .iter()
                .rev()
                .find(|sound| speed_squared >= sound.min_speed_squared)
                .map_or(0.0, |sound| sound.range),
        )
    }

    pub(crate) fn drop_torque(&self, item: i32, t: f32) -> [f32; 3] {
        self.data
            .drop_torques
            .get(&item)
            .map_or([0.0; 3], |torque| {
                let a: [f32; 3] = torque.random_torque_a.into();
                let b: [f32; 3] = torque.random_torque_b.into();
                std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
            })
    }

    pub fn equipped_mobility(
        &self,
        conn: ConnectionId,
        camera_forward: [f32; 3],
    ) -> MobilityModifiers {
        let Some((serial, item_type)) = self.current(conn) else {
            return MobilityModifiers::default();
        };
        if self.firearms.is_firearm(item_type) {
            return self.firearms.mobility_modifiers(serial);
        }
        match item_type {
            item::MICRO_HID => self.microhids.mobility_modifiers(serial),
            item::JAILBIRD => self.jailbirds.mobility_modifiers(serial, camera_forward),
            _ => MobilityModifiers::default(),
        }
    }

    pub fn hume_provider(&self, conn: ConnectionId) -> Option<HumeProvider> {
        let (serial, item_type) = self.current(conn)?;
        if self.firearms.is_firearm(item_type) {
            return self.firearms.hume_provider(serial);
        }
        if item_type == item::SCP1509 {
            return self.scp1509s.hume_provider(serial);
        }
        None
    }

    /// `ItemTierFlags.Common` and `ItemBase.AllowHolster`.
    pub(crate) fn cuffable(&self, conn: ConnectionId) -> bool {
        self.current(conn).is_none_or(|(s, t)| {
            self.data.tiers.get(&t) == Some(&COMMON_TIER) && self.allow_holster(s)
        })
    }

    pub(crate) fn carries_weapon(&self, conn: ConnectionId) -> bool {
        self.items(conn).iter().any(|(_, t)| {
            self.data
                .categories
                .get(t)
                .is_some_and(|c| matches!(*c, category::FIREARM | category::SPECIAL_WEAPON))
        })
    }

    pub(crate) fn can_disarm(&self, conn: ConnectionId) -> bool {
        self.current(conn)
            .is_some_and(|(serial, _)| self.firearms.get(serial).is_some())
    }

    pub(crate) fn holds_weapon(&self, conn: ConnectionId) -> bool {
        self.current(conn)
            .and_then(|(_, t)| self.data.categories.get(&t))
            .is_some_and(|c| {
                matches!(
                    *c,
                    category::FIREARM | category::SPECIAL_WEAPON | category::GRENADE
                )
            })
    }

    pub fn medicine_configs(&self) -> HashMap<i32, crate::medicines::Config> {
        self.data.medicines.clone()
    }

    /// Whether the item's prefab has a `UsableItem` component.
    pub fn is_usable(&self, item_type: i32) -> bool {
        self.data.is_usable(item_type)
    }

    /// Keys whose listeners are driven by a dummy's `DummyKeyEmulator`.
    pub fn dummy_key_actions(&self, item_type: i32) -> &[Descriptor] {
        self.data.dummy_key_actions(item_type)
    }

    /// `Scp1576Item.UseTime` of the headset.
    pub fn scp1576_use_time(&self) -> f64 {
        self.data.scp1576_use_time
    }

    /// `Scp268.UseTime` and `Scp268.MaxCancellableTime` of the hat.
    pub fn scp268_times(&self) -> (f64, f64) {
        (self.data.scp268_use_time, self.data.scp268_cancel_time)
    }

    pub(crate) fn take_grenade_configs(&mut self) -> HashMap<i32, crate::grenades::RawConfig> {
        std::mem::take(&mut self.data.grenades)
    }
    pub fn use_lock(&mut self, serial: u16, activated: Option<bool>) {
        match activated {
            Some(a) => {
                self.use_locks.insert(serial, a);
            }
            None => {
                self.use_locks.remove(&serial);
            }
        }
    }

    pub(crate) fn take_use_lock(&mut self, serial: u16) -> bool {
        self.use_locks.remove(&serial).unwrap_or(false)
    }
    pub fn consume(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let consumed_type = self.item_by_serial(conn, serial);
        self.destroy_item_state(serial);
        if self.current(conn).is_some_and(|(s, _)| s == serial) {
            self.set_current(conn, 0, -1, players, world);
        }
        if let Some(p) = self.players.get_mut(&conn) {
            p.remove_item(serial);
        }
        self.send(conn, players, world, server, now);
        if let Some(item_type) = consumed_type {
            self.pending_item_events.push(PendingItemEvent::Removed {
                conn,
                serial,
                item_type,
                cause: item_event::REMOVED_CONSUMED,
            });
        }
    }

    /// `Inventory.TryGetBodyArmor`: helmet and vest efficacy of the armor carried.
    pub fn body_armor(&self, conn: ConnectionId) -> Option<(i32, i32)> {
        let p = self.players.get(&conn)?;
        p.items
            .iter()
            .find_map(|(_, t)| self.data.armor.get(t).copied())
    }

    pub fn is_ammo(&self, item_type: i32) -> bool {
        self.data.ammo.contains(&item_type)
    }

    /// PB2 Scp953Utils.ValidateItemTypeForPickup. Missing metadata fails closed.
    pub(crate) fn scp953_can_pickup(&self, item: i32) -> bool {
        const BLACKLIST: u32 = 16 | 32 | 64; // SpecialWeapon, Scp, Throwable
        matches!(self.data.rarities.get(&item), Some(0 | 1))
            && self
                .data
                .tiers
                .get(&item)
                .is_some_and(|flags| flags & BLACKLIST == 0)
    }

    /// `ItemBase.Category` of an item type, when extracted.
    pub fn item_category(&self, item_type: i32) -> Option<i32> {
        self.data.categories.get(&item_type).copied()
    }

    /// `Item.Category == SCPItem`, excluding the objectively blacklisted SCP-330.
    pub fn is_scp_objective_item(&self, item_type: i32) -> bool {
        item_type != item::SCP330
            && self.data.categories.get(&item_type) == Some(&category::SCP_ITEM)
    }

    /// `ScpItemPickupObjective`: SCP items implementing `Consumable` use the shorter reward.
    pub fn is_consumable(&self, item_type: i32) -> bool {
        self.data.is_consumable(item_type)
    }

    pub fn worn_armor(&self, conn: ConnectionId) -> Option<(u16, i32)> {
        self.items(conn)
            .into_iter()
            .find(|(_, t)| self.data.armor.contains_key(t))
    }
    /// The worn armor's mobility modifiers (`Inventory.RefreshModifiers` with only armor
    /// among the ported items having any).
    pub fn armor_mobility(&self, conn: ConnectionId) -> Option<ArmorMobility> {
        let (_, t) = self.worn_armor(conn)?;
        self.data.armor_mobility.get(&t).copied()
    }

    pub fn is_armor(&self, item_type: i32) -> bool {
        self.data.armor.contains_key(&item_type)
    }
    pub fn contains_serial(&self, serial: u16) -> bool {
        self.players
            .values()
            .any(|p| p.items.iter().any(|(s, _)| *s == serial))
    }
    /// Reserves a serial for a pickup currently on the ground. Returns false for serial 0 or
    /// an already-reserved serial.
    pub(crate) fn reserve_pickup_serial(&mut self, serial: u16) -> bool {
        serial != 0 && self.pickup_serials.insert(serial)
    }
    /// Releases a ground pickup serial reservation. Idempotent; 0 is never reserved.
    pub(crate) fn release_pickup_serial(&mut self, serial: u16) {
        if serial != 0 {
            self.pickup_serials.remove(&serial);
        }
    }
    pub fn reserve_ammo(&self, conn: ConnectionId, item_type: i32) -> u16 {
        self.players.get(&conn).map_or(0, |p| p.ammo(item_type))
    }
    pub fn ammo_limit(&self, conn: ConnectionId, item_type: i32) -> u16 {
        // InventoryLimits.GetAmmoLimit: the configured limit (ServerConfigSynchronizer),
        // else InventoryLimits.StandardAmmoLimits; a configured 0 means unlimited, and the
        // armor bonus does not apply to it (the C# returns early).
        if let Some(&limit) = self.config_limits.ammo.get(&item_type) {
            if limit == 0 {
                return u16::MAX;
            }
            let extra = self
                .worn_armor(conn)
                .and_then(|(_, t)| self.data.armor_ammo_limits.get(&t))
                .and_then(|m| m.get(&item_type))
                .copied()
                .unwrap_or(0);
            return (i32::from(limit) + extra).clamp(0, u16::MAX as i32) as u16;
        }
        let base = match item_type {
            item::AMMO_12GAUGE => 14,
            item::AMMO_44CAL => 18,
            item::AMMO_556 | item::AMMO_762 | item::AMMO_9 => 40,
            _ => u16::MAX as i32,
        };
        let extra = self
            .worn_armor(conn)
            .and_then(|(_, t)| self.data.armor_ammo_limits.get(&t))
            .and_then(|m| m.get(&item_type))
            .copied()
            .unwrap_or(0);
        (base + extra).clamp(0, u16::MAX as i32) as u16
    }
    pub fn category_limit(&self, conn: ConnectionId, category: i32) -> usize {
        // InventoryLimits.GetCategoryLimit: the configured limit, else
        // StandardCategoryLimits; negative limits count as their magnitude.
        let base: i32 = match self.config_limits.categories.get(&category) {
            Some(&limit) => i32::from(limit),
            None => match category {
                // `InventoryLimits.StandardCategoryLimits`: SCPItem is 2, not 3.
                category::KEYCARD | category::MEDICAL => 3,
                category::SCP_ITEM => 2,
                category::RADIO | category::SPECIAL_WEAPON | category::ARMOR => -1,
                category::FIREARM => 1,
                category::GRENADE => 2,
                _ => MAX_ITEMS as i32,
            },
        };
        let extra = self
            .worn_armor(conn)
            .and_then(|(_, t)| self.data.armor_category_limits.get(&t))
            .and_then(|m| m.get(&category))
            .copied()
            .unwrap_or(0);
        (base + extra).clamp(-8, 8).unsigned_abs() as usize
    }
    #[allow(clippy::too_many_arguments)]
    pub fn collect_ammo(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        amount: u16,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) -> u16 {
        if !self.is_ammo(item_type) || players.get(conn).is_none() {
            return 0;
        }
        let take = amount.min(
            self.ammo_limit(conn, item_type)
                .saturating_sub(self.reserve_ammo(conn, item_type)),
        );
        if let Some(p) = self.players.get_mut(&conn) {
            p.add_ammo(item_type, take as i32);
        } else {
            return 0;
        }
        self.send(conn, players, world, server, now);
        take
    }
    #[allow(clippy::too_many_arguments)]
    pub fn remove_ammo(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        amount: u16,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if amount == 0 || !self.is_ammo(item_type) || self.reserve_ammo(conn, item_type) < amount {
            return false;
        }
        self.players
            .get_mut(&conn)
            .unwrap()
            .add_ammo(item_type, -(amount as i32));
        self.send(conn, players, world, server, now);
        true
    }
    /// Players whose limits shrank: the items (serials) and ammo (type, amount) over them.
    pub fn take_capacity_overflow(&mut self) -> Vec<Overflow> {
        let dirty: Vec<_> = self.dirty_capacity.drain().collect();
        dirty
            .into_iter()
            .filter_map(|conn| {
                let p = self.players.get(&conn)?;
                let mut counts = HashMap::<i32, usize>::new();
                let mut items = Vec::new();
                for &(s, t) in &p.items {
                    let Some(&category) = self.data.categories.get(&t) else {
                        continue;
                    };
                    // Scp330Bag.CountsTowardsCategoryLimit is false. It still occupies
                    // one inventory slot, but does not displace any SCP-category item.
                    if category == category::ARMOR || t == item::SCP330 {
                        continue;
                    }
                    let count = counts.entry(category).or_default();
                    *count += 1;
                    if *count > self.category_limit(conn, category) {
                        items.push(s);
                    }
                }
                let ammo = p
                    .ammo
                    .iter()
                    .filter_map(|(t, n)| {
                        let excess = n.saturating_sub(self.ammo_limit(conn, *t));
                        (excess > 0).then_some((*t, excess))
                    })
                    .collect();
                Some((conn, items, ammo))
            })
            .collect()
    }

    fn is_supported_slot_item(&self, item_type: i32, category: i32) -> bool {
        matches!(
            category,
            category::NONE
                | category::KEYCARD
                | category::MEDICAL
                | category::RADIO
                | category::GRENADE
        ) || self.firearms.is_firearm(item_type)
            || self.data.throwable_items.contains(&item_type)
            || self.data.medicines.contains_key(&item_type)
            || matches!(
                item_type,
                item::MICRO_HID
                    | item::JAILBIRD
                    | item::SCP018
                    | item::SCP207
                    | item::ANTI_SCP207
                    | item::SCP244A
                    | item::SCP244B
                    | item::SCP268
                    | item::SCP500
                    | item::SCP1853
                    | item::SCP2176
                    | item::SCP1509
                    | item::SCP1576
                    | item::SCP330
                    | item::SCP1344 // Every SCP item a pedestal holds: `LockerChamber.SpawnItem` fills the
                                    // pedestals from `LockerLoot.TargetItem`, and `IInventoryRole.CanPickupItem`
                                    // only refuses what a role cannot hold. The hand-written list above used to
                                    // stop at the items with special inventory state, which silently made SCP-268
                                    // (and the rest of the pedestal loot) uncollectable.
            )
    }

    /// Capacity check shared by searches; specialized pickups finish in `Searches`.
    pub fn can_collect(&self, conn: ConnectionId, item_type: i32) -> bool {
        let Some(&category) = self.data.categories.get(&item_type) else {
            return false;
        };
        if item_type == item::SCP330 {
            return self.candy_room(conn) > 0;
        }
        if category == category::AMMO {
            return self.players.contains_key(&conn)
                && self.reserve_ammo(conn, item_type) < self.ammo_limit(conn, item_type);
        }
        if category == category::ARMOR {
            return self
                .players
                .get(&conn)
                .is_some_and(|p| p.items.len() < MAX_ITEMS || self.worn_armor(conn).is_some());
        }
        if !self.is_supported_slot_item(item_type, category) {
            return false;
        }
        let limit = self.category_limit(conn, category);
        let Some(inv) = self.players.get(&conn) else {
            return false;
        };
        inv.items.len() < MAX_ITEMS
            && inv
                .items
                .iter()
                .filter(|(_, t)| {
                    *t != item::SCP330 && self.data.categories.get(t) == Some(&category)
                })
                .count()
                < limit
    }

    /// Transfer the pickup's original serial, without creating a replacement item.
    #[allow(clippy::too_many_arguments)]
    pub fn collect(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.collect_pickup(
            conn,
            serial,
            item_type,
            false,
            false,
            players,
            world,
            server,
            now,
            0,
            item_event::SOURCE_SEARCH,
        )
    }

    /// Collect with tracked pickup identity for the `ItemPickedUp` event.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn collect_tracked(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        from_locker: bool,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
        pickup_net_id: u32,
        source: i32,
    ) -> bool {
        self.collect_pickup(
            conn,
            serial,
            item_type,
            false,
            from_locker,
            players,
            world,
            server,
            now,
            pickup_net_id,
            source,
        )
    }

    /// The same transfer for a gun taken from a locker, which starts SCP-127's greeting timer.
    #[allow(clippy::too_many_arguments)]
    pub fn collect_from_locker(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let collected = self.collect_pickup(
            conn,
            serial,
            item_type,
            false,
            true,
            players,
            world,
            server,
            now,
            0,
            item_event::SOURCE_LOCKER,
        );
        if collected && item_type == item::GUN_SCP127 {
            // ServerOnPickedUp selects the locker gun before the manager's OnAdded RPC.
            self.select_serial(conn, serial, players, world);
            let ctx = self.scp127_owner_context(conn, players);
            let effects = self.firearms.set_scp127_owner(serial, &ctx);
            self.push_effects(conn, serial, item_type, effects);
        }
        collected
    }

    /// Fills the pickup net ID into the most recent queued collect/drop entry.
    pub(crate) fn patch_pickup_net_id(&mut self, conn: ConnectionId, serial: u16, net_id: u32) {
        if let Some(slot) =
            self.pending_item_events
                .iter_mut()
                .rev()
                .find_map(|entry| match entry {
                    PendingItemEvent::PickedUp {
                        conn: c,
                        serial: s,
                        pickup_net_id,
                        ..
                    } if *c == conn && *s == serial => Some(pickup_net_id),
                    _ => None,
                })
        {
            *slot = net_id;
        }
    }

    pub(crate) fn patch_drop_net_id(&mut self, conn: ConnectionId, serial: u16, net_id: u32) {
        if let Some(slot) =
            self.pending_item_events
                .iter_mut()
                .rev()
                .find_map(|entry| match entry {
                    PendingItemEvent::Dropped {
                        conn: c,
                        serial: s,
                        pickup_net_id,
                        ..
                    } if *c == conn && *s == serial => Some(pickup_net_id),
                    _ => None,
                })
        {
            *slot = net_id;
        }
    }

    /// `Scp914ItemProcessor.UpgradeInventoryItem` validates the pickup, then adds the item
    /// directly. This bypasses `ArmorSearchCompletor.Complete`, which drops existing armor.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn collect_scp914_result(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.collect_pickup(
            conn,
            serial,
            item_type,
            true,
            false,
            players,
            world,
            server,
            now,
            0,
            item_event::SOURCE_SCP914,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_pickup(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        allow_additional_armor: bool,
        from_locker: bool,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
        pickup_net_id: u32,
        source: i32,
    ) -> bool {
        if serial == 0
            || players.get(conn).is_none()
            || !self.can_collect(conn, item_type)
            || self
                .players
                .values()
                .any(|p| p.items.iter().any(|(s, _)| *s == serial))
        {
            return false;
        }
        let Some(inventory) = self.players.get(&conn) else {
            return false;
        };
        if self.is_ammo(item_type)
            || inventory.items.len() >= MAX_ITEMS
            || (!allow_additional_armor
                && self.is_armor(item_type)
                && self.worn_armor(conn).is_some())
        {
            return false;
        }
        if self.firearms.is_firearm(item_type)
            && !self
                .firearms
                .get(serial)
                .is_some_and(|f| f.item_type == item_type)
        {
            return false;
        }
        if let Some(p) = self.players.get_mut(&conn) {
            p.insert_item(serial, item_type);
        }
        // The pickup is no longer on the ground; the carried item now keeps the serial live.
        self.release_pickup_serial(serial);
        if self.is_armor(item_type) {
            self.dirty_capacity.insert(conn);
        }
        // `Scp127MagazineModule.OnAdded`: offline regeneration credit, and the tier record
        // follows the new owner (`Scp127TierManagerModule`).
        if item_type == item::GUN_SCP127 {
            let effects = self.firearms.on_picked_up(serial, from_locker, now);
            self.push_effects(conn, serial, item_type, effects);
            if !from_locker {
                let ctx = self.scp127_owner_context(conn, players);
                let effects = self.firearms.set_scp127_owner(serial, &ctx);
                self.push_effects(conn, serial, item_type, effects);
            }
        }
        let effects = self.firearms.resync(serial);
        self.push_effects(conn, serial, item_type, effects);
        self.send(conn, players, world, server, now);
        self.pending_item_events.push(PendingItemEvent::PickedUp {
            conn,
            serial,
            item_type,
            pickup_net_id,
            from_locker,
            source,
        });
        true
    }

    pub fn scp330_use_time(&self) -> Option<f64> {
        self.data.scp330_use_time
    }

    pub(crate) fn scp1344_use_time(&self) -> Option<f64> {
        self.data.scp1344_use_time
    }

    pub(crate) fn jar_settings(&self) -> &HashMap<i32, std::sync::Arc<crate::scp244::Settings>> {
        &self.data.jar_settings
    }

    pub(crate) fn set_scp1344_wearable(&mut self, conn: ConnectionId, worn: bool) {
        if worn {
            self.scp1344_wearers.insert(conn);
        } else {
            self.scp1344_wearers.remove(&conn);
        }
    }

    /// `Scp268.IsWorn`: `Owner.EnableWearables(WearableElements.Scp268Hat)` / `DisableWearables`.
    pub(crate) fn set_scp268_wearable(&mut self, conn: ConnectionId, worn: bool) {
        if worn {
            self.scp268_wearers.insert(conn);
        } else {
            self.scp268_wearers.remove(&conn);
        }
    }

    pub(crate) fn block_equip(&mut self, serial: u16, blocked: bool) {
        if blocked {
            self.blocked_equips.insert(serial);
        } else {
            self.blocked_equips.remove(&serial);
        }
    }

    fn candy_bag(&self, conn: ConnectionId) -> Option<u16> {
        self.players
            .get(&conn)?
            .items
            .iter()
            .find_map(|&(serial, item_type)| (item_type == item::SCP330).then_some(serial))
    }

    pub fn candies(&self, conn: ConnectionId, serial: u16) -> Option<&[Candy]> {
        if self.item_by_serial(conn, serial) != Some(item::SCP330) {
            return None;
        }
        self.candy_bags.get(&serial).map(Vec::as_slice)
    }

    /// `Scp330Bag.CanAddCandy`: a new bag needs a slot, an existing one only needs room inside.
    pub(crate) fn candy_room(&self, conn: ConnectionId) -> usize {
        let Some(inventory) = self.players.get(&conn) else {
            return 0;
        };
        match self.candy_bag(conn) {
            Some(serial) => MAX_CANDIES - self.candy_bags.get(&serial).map_or(0, Vec::len),
            None if inventory.items.len() < MAX_ITEMS => MAX_CANDIES,
            None => 0,
        }
    }

    /// `Scp330Bag.ServerProcessPickup`: take only what fits and keep the serial for a new bag.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn collect_candies(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        stored: &mut Vec<Candy>,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
        pickup_net_id: u32,
        source: i32,
    ) -> bool {
        let count = self.candy_room(conn).min(stored.len());
        if count == 0 {
            return false;
        }
        let bag = match self.candy_bag(conn) {
            Some(bag) => bag,
            None if self.collect_tracked(
                conn,
                serial,
                item::SCP330,
                false,
                players,
                world,
                server,
                now,
                pickup_net_id,
                source,
            ) =>
            {
                serial
            }
            None => return false,
        };
        self.candy_bags
            .entry(bag)
            .or_default()
            .extend(stored.drain(..count));
        self.send_candies(conn, bag, server, now);
        true
    }

    /// `Scp330Bag.TryAddCandy` / `InventoryExtensions.GrantCandy`.
    #[allow(clippy::too_many_arguments)]
    pub fn grant_candy(
        &mut self,
        conn: ConnectionId,
        candy: Candy,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<u16> {
        if players.get(conn).is_none() || self.candy_room(conn) == 0 {
            return None;
        }
        let existing = self.candy_bag(conn);
        let serial = match existing {
            Some(serial) => serial,
            None => self.add_item(conn, item::SCP330, AddReason::AdminCommand)?,
        };
        self.candy_bags.entry(serial).or_default().push(candy);
        if existing.is_none() {
            self.send(conn, players, world, server, now);
        } else {
            self.send_candies(conn, serial, server, now);
        }
        Some(serial)
    }

    pub(crate) fn duplicate_black_candy(&mut self, conn: ConnectionId, serial: u16) {
        if self.candies(conn, serial).is_some()
            && let Some(bag) = self.candy_bags.get_mut(&serial)
        {
            bag.extend(std::iter::repeat_n(
                Candy::Black,
                (MAX_CANDIES - bag.len()).min(2),
            ));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn remove_candy(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        index: usize,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<Candy> {
        let candy = *self.candies(conn, serial)?.get(index)?;
        let list = self.candy_bags.get_mut(&serial)?;
        list.remove(index);
        if list.is_empty() {
            self.consume(conn, serial, players, world, server, now);
        } else {
            self.send_candies(conn, serial, server, now);
        }
        Some(candy)
    }

    pub(crate) fn take_candies(&mut self, serial: u16) -> Vec<Candy> {
        self.candy_bags.remove(&serial).unwrap_or_default()
    }

    fn send_candies(&self, conn: ConnectionId, serial: u16, server: &mut MirrorServer, now: f64) {
        if let Some(list) = self.candy_bags.get(&serial).filter(|list| !list.is_empty()) {
            server.send_packed(conn, &crate::scp330::sync(serial, list), RELIABLE, now);
        }
    }

    /// Initialize a map item once, before its pickup is spawned. Its serial is retained when
    /// collected, including magazine, chamber, attachment code, energy, wear and cooldowns.
    pub fn distribute_pickup(&mut self, serial: u16, item_type: i32) {
        if item_type == item::RADIO {
            // PB1 RadioPickup starts off, even though a RadioItem granted
            // without a pickup starts on. Collecting preserves the pickup state.
            self.radios
                .entry(serial)
                .or_insert(crate::item_states::RadioState {
                    enabled: false,
                    ..Default::default()
                });
        }
        self.initialize_pickup(serial, item_type, AddReason::MapPickup);
    }

    pub(crate) fn initialize_pickup(&mut self, serial: u16, item_type: i32, reason: AddReason) {
        self.ensure_card(
            serial,
            item_type,
            crate::keycards::CardOrigin::Pickup {
                scp914: reason == AddReason::Scp914,
                seed: serial,
            },
        );
        self.ensure_simple(serial, item_type);
        if self.firearms.is_firearm(item_type) {
            let mut bank = PlayerInventory::default();
            let effects = self
                .firearms
                .on_added(serial, item_type, reason, 0, &mut bank);
            self.push_effects(sl_net::world::HOST_CONNECTION, serial, item_type, effects);
        } else {
            let effects = match item_type {
                item::MICRO_HID => self.microhids.on_added(serial, reason),
                item::JAILBIRD => self.jailbirds.on_added(serial, reason),
                item::MARSHMALLOW => {
                    self.marshmallows.on_added(serial, reason);
                    Vec::new()
                }
                item::SCP1509 => self.scp1509s.on_added(serial, reason),
                _ => Vec::new(),
            };
            self.push_effects(sl_net::world::HOST_CONNECTION, serial, item_type, effects);
        }
    }

    /// `KeycardDetailSynchronizer.ServerProcessPickup` / `ServerProcessItem`: the first payload
    /// of a serial wins (`Database.ContainsKey`), so a picked-up card keeps its fake name.
    fn ensure_card(&mut self, serial: u16, item_type: i32, origin: crate::keycards::CardOrigin) {
        if self.card_states.contains_key(&serial) {
            return;
        }
        let Some(details) = self.data.keycard_details.get(&item_type) else {
            return;
        };
        let nametag = self.data.keycard_nametags.get(&item_type);
        let Ok(payload) =
            crate::keycards::payload(details, serial, &Default::default(), nametag, origin)
        else {
            return;
        };
        let perms = self
            .data
            .keycard_permissions
            .get(&item_type)
            .copied()
            .unwrap_or(0);
        self.item_messages
            .push(crate::keycards::message(serial, &payload));
        self.card_states.insert(serial, (perms, payload));
    }

    fn ensure_simple(&mut self, serial: u16, item_type: i32) {
        if item_type == item::RADIO {
            self.radios.entry(serial).or_default();
        }
        if is_light(item_type) {
            self.lights.entry(serial).or_insert(false);
        }
    }

    pub fn on_radio_command(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        let [command] = payload else { return false };
        if *command > 2 {
            return false;
        }
        let Some(serial) = self.first_radio(conn) else {
            return true;
        };
        // `RadioItem`: ChangeRange wraps at `Ranges.Length` (15.0 ships two ranges).
        let count = match self.data.radio_idle_costs.len() {
            0 => 4,
            len => len,
        };
        if let Some(state) = self.radios.get_mut(&serial) {
            let before = (state.enabled, state.range);
            state.command(*command, count);
            if conn >= 0 && (state.enabled, state.range) != before {
                self.pending_item_events
                    .push(PendingItemEvent::RadioToggled {
                        conn,
                        serial,
                        enabled: state.enabled,
                        range: i32::from(state.range),
                    });
            }
        }
        true
    }

    fn first_radio(&self, conn: ConnectionId) -> Option<u16> {
        self.players
            .get(&conn)?
            .items
            .iter()
            .find_map(|&(s, t)| (t == item::RADIO).then_some(s))
    }

    pub(crate) fn radio_usable(&self, conn: ConnectionId) -> bool {
        self.first_radio(conn)
            .and_then(|s| self.radios.get(&s))
            .is_some_and(|r| r.enabled && r.battery > 0.0)
    }

    /// `FlashlightNetworkHandler` state of a held light; used by emulated dummy keys.
    pub fn light_enabled(&self, serial: u16) -> bool {
        self.lights.get(&serial).copied().unwrap_or(true)
    }

    pub fn on_light(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        let mut r = NetworkReader::new(payload);
        let (Ok(serial), Ok(enabled)) = (r.read_u16(), r.read_bool()) else {
            return false;
        };
        if r.remaining() != 0 {
            return false;
        }
        if serial == 0 {
            return true;
        } // the late-join snapshot is already sent on AddPlayer
        if self
            .current(conn)
            .is_some_and(|(s, t)| s == serial && is_light(t))
        {
            self.lights.insert(serial, enabled);
            self.item_messages
                .push(crate::item_states::light_message(serial, enabled));
        }
        true
    }

    pub fn radio_snapshots(&self, players: &Players) -> Vec<Vec<u8>> {
        self.players
            .iter()
            .filter_map(|(conn, inv)| {
                let (serial, _) = inv.items.iter().find(|(_, t)| *t == item::RADIO)?;
                Some(self.radios.get(serial)?.message(players.get(*conn)?.net_id))
            })
            .collect()
    }

    pub fn armor_snapshots(&self, players: &Players) -> Vec<(ConnectionId, Vec<u8>)> {
        self.players.keys().filter_map(|&conn| {
            const SCP268: u8 = 1; // WearableElements.Scp268Hat
            const SCP1344: u8 = 2; // WearableElements.Scp1344Goggles
            const ARMOR: u8 = 4; // WearableElements.Armor
            const MESSAGE: &str = "PlayerRoles.FirstPersonControl.Thirdperson.Subcontrollers.Wearables.WearableSyncMessage";
            let net_id = players.get(conn)?.net_id;
            let armor = self.worn_armor(conn).map(|(_, t)| t);
            let mut flags = if armor.is_some() { ARMOR } else { 0 };
            if self.scp1344_wearers.contains(&conn) { flags |= SCP1344; }
            if self.scp268_wearers.contains(&conn) { flags |= SCP268; }
            // The hat and goggles have no wearable syncvars; only the armor writes one
            // byte (`BodyArmorItemType`) into the message payload.
            let mut w = NetworkWriter::new();
            w.write_u32(net_id).write_u8(flags).write_u8(u8::from(armor.is_some()));
            if let Some(t) = armor { w.write_i8(t as i8); }
            Some((conn, mirror_proto::pack(mirror_proto::message_id(MESSAGE), w.as_bytes())))
        }).collect()
    }
    pub fn take_armor_updates(&mut self, players: &Players) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for (conn, msg) in self.armor_snapshots(players) {
            if self.armor_sent.get(&conn) != Some(&msg) {
                self.armor_sent.insert(conn, msg.clone());
                out.push(msg);
            }
        }
        out
    }

    pub fn radio_state(&self, serial: u16) -> Option<crate::item_states::RadioState> {
        self.radios.get(&serial).copied()
    }

    /// `RadioItem.ServerOnUpgraded`: `BatteryPercent = 100` and `SendStatusMessage()`. Enabled,
    /// range and loudspeaker mode are untouched; the status message comes from the normal
    /// change-diff in `take_radio_updates`.
    pub fn on_scp914_upgraded_radio(&mut self, serial: u16) {
        if let Some(radio) = self.radios.get_mut(&serial) {
            radio.battery = 1.0;
        }
    }

    pub(crate) fn take_depleted_world_radios(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.depleted_world_radios)
    }

    pub fn take_radio_updates(&mut self, players: &Players) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for (&conn, inv) in &self.players {
            let Some(handle) = players.get(conn) else {
                continue;
            };
            let msg = inv
                .items
                .iter()
                .find(|(_, t)| *t == item::RADIO)
                .and_then(|(s, _)| self.radios.get(s))
                .copied()
                .unwrap_or(crate::item_states::RadioState {
                    enabled: false,
                    range: 0,
                    battery: 0.0,
                })
                .message(handle.net_id);
            if self.radio_sent.get(&conn) != Some(&msg) {
                self.radio_sent.insert(conn, msg.clone());
                out.push(msg);
            }
        }
        out
    }

    pub(crate) fn update_scp1576_horn(&mut self, serial: u16, motion: crate::scp1576::HornMotion) {
        self.scp1576_horns.entry(serial).or_default().apply(motion);
    }

    pub(crate) fn restore_scp1576_horn(&mut self, serial: u16, horn: u8) {
        self.scp1576_horns
            .insert(serial, crate::scp1576::Horn::from_pickup(horn));
    }

    pub fn apply_pickup_state(
        &self,
        schema: &sl_proto::Schema,
        template: &sl_proto::ObjectTemplate,
        object: &mut sl_net::world::NetObject,
        serial: u16,
    ) -> Result<(), crate::objects::ObjectError> {
        if let Some(horn) = self.scp1576_horns.get(&serial)
            && template.behaviour_index(crate::scp1576::PICKUP).is_some()
        {
            crate::objects::set_sync_var(
                schema,
                template,
                object,
                crate::scp1576::PICKUP,
                crate::scp1576::PICKUP_HORN,
                json!(horn.pickup_byte()),
            )?;
        }
        if let Some(radio) = self.radios.get(&serial) {
            crate::objects::set_sync_var(
                schema,
                template,
                object,
                "InventorySystem.Items.Radio.RadioPickup",
                "SavedEnabled",
                json!(radio.enabled),
            )?;
            crate::objects::set_sync_var(
                schema,
                template,
                object,
                "InventorySystem.Items.Radio.RadioPickup",
                "SavedRange",
                json!(radio.range),
            )?;
        }
        if self.jailbirds.get(serial).is_some()
            && template
                .behaviour_index("InventorySystem.Items.Jailbird.JailbirdPickup")
                .is_some()
        {
            crate::objects::set_sync_var(
                schema,
                template,
                object,
                "InventorySystem.Items.Jailbird.JailbirdPickup",
                "Wear",
                json!(self.jailbirds.pickup_wear(serial)),
            )?;
        }
        Ok(())
    }

    /// `KeycardItem.Details` of a keycard, in prefab order (`None` for other items).
    pub fn keycard_details(&self, item_type: i32) -> Option<&[String]> {
        self.data.keycard_details.get(&item_type).map(Vec::as_slice)
    }

    /// Every keycard item type (`InventoryItemLoader.AvailableItems` filtered to keycards).
    pub fn keycard_types(&self) -> Vec<i32> {
        self.data.keycard_details.keys().copied().collect()
    }

    fn validate_card_options(
        &self,
        item_type: i32,
        options: &crate::keycards::CardOptions,
    ) -> Result<(), String> {
        let counts = self
            .data
            .card_variant_counts
            .get(&item_type)
            .copied()
            .unwrap_or((1, 1));
        if options.wear as usize >= counts.0 || options.rank as usize >= counts.1 {
            return Err("card wear/rank index is outside this prefab's variants; regenerate items.json if outdated".into());
        }
        options.validate()
    }

    pub fn configure_card(
        &mut self,
        serial: u16,
        item_type: i32,
        options: &crate::keycards::CardOptions,
    ) -> Result<(), String> {
        self.validate_card_options(item_type, options)?;
        let details = self
            .data
            .keycard_details
            .get(&item_type)
            .ok_or("not a keycard")?;
        if !details.iter().any(|s| s.ends_with("CustomPermsDetail")) {
            return Err("card is not customizable".into());
        }
        let nametag = self.data.keycard_nametags.get(&item_type);
        let payload = crate::keycards::payload(
            details,
            serial,
            options,
            nametag,
            crate::keycards::CardOrigin::Item {
                owner: None,
                role: crate::roles::role::NONE,
            },
        )?;
        let permissions = level_permissions(
            options.containment as i64,
            options.armory as i64,
            options.admin as i64,
        );
        self.item_messages
            .push(crate::keycards::message(serial, &payload));
        self.card_states.insert(serial, (permissions, payload));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn give_card(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        options: &crate::keycards::CardOptions,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<u16, String> {
        self.validate_card_options(item_type, options)?;
        let details = self
            .data
            .keycard_details
            .get(&item_type)
            .ok_or("not a keycard")?;
        if !details.iter().any(|s| s.ends_with("CustomPermsDetail")) {
            return Err("card is not customizable".into());
        }
        crate::keycards::payload(
            details,
            0,
            options,
            self.data.keycard_nametags.get(&item_type),
            crate::keycards::CardOrigin::Item {
                owner: None,
                role: crate::roles::role::NONE,
            },
        )?;
        let serial = self
            .give(conn, item_type, 1, players, world, server, now)
            .ok_or("inventory is full")?;
        self.configure_card(serial, item_type, options)?;
        Ok(serial)
    }

    pub fn item_snapshots(&self) -> Vec<Vec<u8>> {
        self.card_states
            .iter()
            .map(|(s, (_, p))| crate::keycards::message(*s, p))
            .chain(
                self.lights
                    .iter()
                    .map(|(s, e)| crate::item_states::light_message(*s, *e)),
            )
            .collect()
    }

    /// Whether a keycard's inspection animation is running (`KeycardItem.StartInspectTimes`).
    pub fn keycard_inspecting(&self, serial: u16) -> bool {
        self.card_inspections.contains_key(&serial)
    }

    /// `KeycardItem.ServerOnNewPlayerConnected`: one template RPC holds every active serial
    /// and its original network start time, so a late spectator can seek the animation.
    pub fn keycard_inspect_snapshot(&self) -> Option<(u16, i32, Vec<u8>)> {
        let item_type = self.card_inspections.values().next()?.0;
        let mut entries: Vec<_> = self.card_inspections.iter().collect();
        entries.sort_unstable_by_key(|(serial, _)| **serial);
        let mut w = NetworkWriter::new();
        w.write_u8(crate::keycards::autosync::NEW_PLAYER_FULL_RESYNC);
        for (serial, (_, start)) in entries {
            w.write_u16(*serial).write_f64(*start);
        }
        Some((0, item_type, w.into_bytes()))
    }

    /// `ChaosKeycardItem.ServerOnNewPlayerConnected`: a template-only snapshot.
    pub(crate) fn chaos_snake_snapshot(&self) -> Option<(u16, i32, Vec<u8>)> {
        let payload = crate::keycards::snake::snapshot(self.chaos_snakes.iter())?;
        Some((0, item::KEYCARD_CHAOS_INSURGENCY, payload))
    }

    /// `KeycardItem.OnUsed`: notify every client about the currently held card.
    pub fn on_keycard_permission_used(
        &mut self,
        conn: ConnectionId,
        feedback: &crate::doors::PermissionFeedback,
    ) {
        let Some((serial, item_type)) = self.current(conn).filter(|(_, t)| is_keycard(*t)) else {
            return;
        };
        // `SingleUseKeycardItem.OnUsed`: only a successful use consumes the card.
        if feedback.success
            && let Some(card) = self.data.single_use_keycards.get(&item_type)
        {
            self.single_use.insert(serial, card.time_to_destroy);
        }
        self.card_inspections.remove(&serial);
        let mut effects = vec![Effect::Rpc {
            to: crate::firearms::To::All,
            payload: vec![
                crate::keycards::autosync::ON_KEYCARD_USED,
                u8::from(feedback.success),
            ],
        }];
        if item_type == item::KEYCARD_CHAOS_INSURGENCY
            && let Some(requester) = &feedback.requester
        {
            let mut payload = NetworkWriter::new();
            payload
                .write_u8(crate::keycards::autosync::CUSTOM)
                .write_u8(crate::keycards::chaos::USE_DETAILS)
                .write_u16(feedback.required)
                .write_string(Some(requester));
            effects.push(Effect::Rpc {
                to: crate::firearms::To::All,
                payload: payload.into_bytes(),
            });
        }
        self.push_effects(conn, serial, item_type, effects);
    }

    pub fn take_item_messages(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.item_messages)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn release_item(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        drop_reason: i32,
    ) -> Option<i32> {
        // The two native AllowDropping overrides permit a pickup drop even when a
        // normal item switch cannot holster the equipped weapon. Keep SCP-914's
        // independent transformation guard and all usable-item locks intact.
        let drop_override = drop_reason != item_event::DROP_SCP914
            && self.unconditional_drop(serial);
        if self.use_locks.contains_key(&serial) || (!drop_override && !self.allow_holster(serial)) {
            return None;
        }
        let p = self.players.get(&conn)?;
        let &(_, item_type) = p.items.iter().find(|(s, _)| *s == serial)?;
        let category = self.data.categories.get(&item_type).copied()?;
        if category != category::ARMOR && !self.is_supported_slot_item(item_type, category) {
            return None;
        }
        if drop_reason != item_event::DROP_SCP914 && item_type == item::PARTICLE_DISRUPTOR {
            self.firearms.prepare_disruptor_drop(serial, now);
        }
        let effects = self.holster_effects(conn, serial, item_type);
        self.push_effects(conn, serial, item_type, effects);
        if self.firearms.is_firearm(item_type) {
            let reset = self.firearms.on_pickup_removed(serial);
            self.push_effects(conn, serial, item_type, reset);
        }
        // `Scp127MagazineModule.OnRemoved`: the drop pauses regeneration and the greetings
        // trigger says goodbye with the previous owner's `ReferenceHub`.
        if item_type == item::GUN_SCP127 {
            let ctx = self.scp127_owner_context(conn, players);
            let effects = self.firearms.on_dropped(serial, &ctx, now);
            self.push_effects(conn, serial, item_type, effects);
        }
        if self.current(conn).is_some_and(|(s, _)| s == serial) {
            self.set_current(conn, 0, -1, players, world);
        }
        if let Some(p) = self.players.get_mut(&conn) {
            p.remove_item(serial);
        }
        if category == category::ARMOR {
            self.dirty_capacity.insert(conn);
        }
        // ChaosKeycardItem.OnRemoved ends the visual session even if the pickup
        // survives and its item serial is reused by the next owner.
        self.chaos_snakes.remove(&serial);
        // OnRemoved has already copied the horn to the new pickup's initial state.
        self.scp1576_horns.remove(&serial);
        // Firearms, Micro-HIDs, Jailbirds, Marshmallows and SCP-1509 stay in their
        // serial-indexed registries while on the ground.
        self.send(conn, players, world, server, now);
        self.pending_item_events.push(PendingItemEvent::Dropped {
            conn,
            serial,
            item_type,
            pickup_net_id: 0,
            reason: drop_reason,
        });
        Some(item_type)
    }

    fn holster_effects(&mut self, conn: ConnectionId, serial: u16, item_type: i32) -> Vec<Effect> {
        if is_keycard(item_type) {
            self.card_inspections.remove(&serial);
            return vec![Effect::Rpc {
                to: crate::firearms::To::All,
                payload: vec![crate::keycards::autosync::INSPECT, 0],
            }];
        }
        if self.firearms.is_firearm(item_type) {
            let Some(inv) = self.players.get_mut(&conn) else {
                return self.firearms.on_holstered(serial);
            };
            return self.firearms.on_holstered_with_bank(serial, inv);
        }
        match item_type {
            item::MICRO_HID => self.microhids.on_holstered(serial),
            item::JAILBIRD => self.jailbirds.on_holstered(serial),
            item::SCP1509 => self.scp1509s.on_holstered(serial),
            _ => Vec::new(),
        }
    }

    fn equip_effects(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        now: f64,
    ) -> Vec<Effect> {
        if self.firearms.is_firearm(item_type) {
            let ctx = self
                .players
                .get(&conn)
                .map(|p| p.owner_context)
                .unwrap_or_default();
            return self.firearms.on_equipped_with_context(serial, &ctx, now);
        }
        match item_type {
            item::MICRO_HID => self.microhids.on_equipped(serial, now),
            item::JAILBIRD => self.jailbirds.on_equipped(serial, now),
            item::SCP1509 => self.scp1509s.on_equipped(serial, now),
            _ => Vec::new(),
        }
    }

    pub(crate) fn destroy_item_state(&mut self, serial: u16) {
        self.release_pickup_serial(serial);
        self.custom_items.on_item_destroyed(serial);
        self.card_inspections.remove(&serial);
        self.chaos_snakes.remove(&serial);
        self.single_use.remove(&serial);
        self.tape_uses.remove(&serial);
        self.firearms.on_removed(serial);
        self.microhids.destroy_serial(serial);
        self.jailbirds.destroy_serial(serial);
        self.marshmallows.destroy_serial(serial);
        self.scp1509s.destroy_serial(serial);
        self.scp1576_horns.remove(&serial);
        self.radios.remove(&serial);
        self.candy_bags.remove(&serial);
        self.blocked_equips.remove(&serial);
        self.use_locks.remove(&serial);
        self.acquisition_confirmed.remove(&serial);
    }

    /// `AttachmentsSetupPreference`: the attachment code a player wants on a weapon.
    pub fn on_preference(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        let mut r = NetworkReader::new(payload);
        let (Ok(weapon), Ok(code)) = (r.read_u8(), r.read_u32()) else {
            return false;
        };
        if r.remaining() != 0 {
            return false;
        }
        self.preferences
            .entry(conn)
            .or_default()
            .insert(weapon as i32, code);
        true
    }

    fn preference(&self, conn: ConnectionId, item_type: i32) -> u32 {
        self.preferences
            .get(&conn)
            .and_then(|p| p.get(&item_type))
            .copied()
            .unwrap_or(0)
    }

    /// Adds an item to a player (`ServerAddItem`); firearms get their attachments and magazine.
    fn add_item(&mut self, conn: ConnectionId, item_type: i32, reason: AddReason) -> Option<u16> {
        let p = self.players.get(&conn)?;
        if p.items.len() >= MAX_ITEMS {
            return None;
        }
        let serial = self.next_serial();
        if serial == 0 {
            return None;
        }
        let owner = self.card_owners.get(&conn).cloned();
        let role = self
            .card_roles
            .get(&conn)
            .copied()
            .unwrap_or(crate::roles::role::NONE);
        self.ensure_card(
            serial,
            item_type,
            crate::keycards::CardOrigin::Item {
                owner: owner.as_deref(),
                role,
            },
        );
        self.ensure_simple(serial, item_type);
        let preference = self.preference(conn, item_type);
        let inv = self.players.get_mut(&conn)?;
        inv.insert_item(serial, item_type);
        if self.firearms.is_firearm(item_type) {
            let effects = self
                .firearms
                .on_added(serial, item_type, reason, preference, inv);
            self.push_effects(conn, serial, item_type, effects);
        } else {
            let effects = match item_type {
                item::MICRO_HID => self.microhids.on_added(serial, reason),
                item::JAILBIRD => self.jailbirds.on_added(serial, reason),
                item::MARSHMALLOW => {
                    self.marshmallows.on_added(serial, reason);
                    self.pending_auto_select.push((conn, serial));
                    Vec::new()
                }
                item::SCP1509 => self.scp1509s.on_added(serial, reason),
                _ => Vec::new(),
            };
            self.push_effects(conn, serial, item_type, effects);
        }
        Some(serial)
    }

    /// The `give` console command: an item (`ItemAddReason.AdminCommand`, so firearms come
    /// loaded) or, for ammo, that many rounds.
    #[allow(clippy::too_many_arguments)]
    pub fn give(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        amount: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<u16> {
        self.players.entry(conn).or_default();
        if item_type == item::SCP330 {
            return self.grant_candy(
                conn,
                Candy::random(&mut rand::thread_rng()),
                players,
                world,
                server,
                now,
            );
        }
        let result = if self.is_ammo(item_type) {
            self.players
                .get_mut(&conn)?
                .add_ammo(item_type, amount as i32);
            Some(0)
        } else {
            self.add_item(conn, item_type, AddReason::AdminCommand)
        };
        if item_type == item::GUN_SCP127
            && let Some(serial) = result.filter(|s| *s != 0)
        {
            let ctx = self.scp127_owner_context(conn, players);
            let effects = self.firearms.set_scp127_owner(serial, &ctx);
            self.push_effects(conn, serial, item_type, effects);
        }
        self.send(conn, players, world, server, now);
        result
    }

    /// `TargetRefreshAmmo` after firearms moved ammo.
    pub fn refresh(
        &self,
        conn: ConnectionId,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.send(conn, players, world, server, now);
    }

    /// An `AutosyncMessage` from a client about one of its items. An error is a message that
    /// does not deserialize.
    pub fn on_autosync(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        now: f64,
    ) -> Result<(), mirror_proto::ReadError> {
        self.on_autosync_with_context(conn, payload, &OwnerContext::default(), now)
    }

    pub fn on_autosync_with_context(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        ctx: &OwnerContext,
        now: f64,
    ) -> Result<(), mirror_proto::ReadError> {
        let (serial, item_type, data) = crate::firearms::read_autosync(payload)?;
        if item_type == item::KEYCARD_CHAOS_INSURGENCY
            && let [crate::keycards::autosync::CUSTOM, body @ ..] = data.as_slice()
        {
            if self.item_by_serial(conn, serial) != Some(item_type) {
                return Ok(());
            }
            use crate::keycards::snake::Command;
            match Command::read(body)? {
                Command::Ignore => return Ok(()),
                Command::Move(_) => {}
                command => self.chaos_snakes.entry(serial).or_default().apply(command),
            }
            self.push_effects(
                conn,
                serial,
                item_type,
                vec![Effect::Rpc {
                    to: crate::firearms::To::All,
                    payload: data,
                }],
            );
            return Ok(());
        }
        if is_keycard(item_type) && data.first() == Some(&crate::keycards::autosync::INSPECT) {
            let [_, state @ (0 | 1)] = data.as_slice() else {
                return Err(mirror_proto::ReadError::InvalidData(
                    "invalid keycard inspect",
                ));
            };
            if self.item_by_serial(conn, serial) != Some(item_type) {
                return Err(mirror_proto::ReadError::InvalidData(
                    "unowned keycard inspect",
                ));
            }
            // A delayed request can arrive after a selection command on another channel.
            if *state == 1 && self.current(conn) != Some((serial, item_type)) {
                return Ok(());
            }
            let changed = if *state == 1 {
                if !self.data.keycard_inspect_allowed.contains(&item_type) {
                    // The original echoes the request, but its template ignores inspect for
                    // this prefab (for example the Surface Access Pass).
                    true
                } else if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.card_inspections.entry(serial)
                {
                    entry.insert((item_type, now));
                    true
                } else {
                    false
                }
            } else {
                self.card_inspections.remove(&serial);
                true
            };
            if changed {
                self.push_effects(
                    conn,
                    serial,
                    item_type,
                    vec![Effect::Rpc {
                        to: crate::firearms::To::All,
                        payload: vec![crate::keycards::autosync::INSPECT, *state],
                    }],
                );
            }
            return Ok(());
        }
        // TapeItem.ServerProcessCmd: an empty command while the tape is held starts the
        // flamingo spawner (the session decides success and sends the public RPC). The first
        // command also enters `_using`; later commands while it is set are ignored.
        if item_type == item::SCP1507_TAPE
            && self.current(conn) == Some((serial, item_type))
            && data.is_empty()
        {
            // `TapeItem.ServerProcessCmd`: `base.IsEquipped && !_using &&
            // !base.Owner.HasBlock(BlockedInteraction.ItemPrimaryAction)`.
            if !ctx.item_primary_action_blocked && self.begin_tape_use(serial) {
                self.tape_requests.push((conn, serial));
            }
            return Ok(());
        }
        if item_type == item::COIN
            && self.current(conn) == Some((serial, item_type))
            && data.is_empty()
        {
            if ctx.item_primary_action_blocked || ctx.item_usage_blocked {
                return Ok(());
            }
            if self
                .coin_flips
                .get(&serial)
                .is_none_or(|last| now - last >= 0.6)
            {
                self.coin_flips.insert(serial, now);
                self.push_effects(
                    conn,
                    serial,
                    item_type,
                    vec![Effect::Rpc {
                        to: crate::firearms::To::All,
                        payload: vec![rand::random::<bool>() as u8],
                    }],
                );
            }
            return Ok(());
        }
        let Some(inv) = self.players.get_mut(&conn) else {
            return Ok(());
        };
        if !inv.items.contains(&(serial, item_type)) {
            return Ok(());
        }
        let effects = if self.firearms.is_firearm(item_type) {
            self.firearms
                .on_command_with_context(serial, &data, inv, ctx, now)?
        } else {
            match item_type {
                item::MICRO_HID => self.microhids.on_command(serial, &data, now)?,
                item::JAILBIRD => self.jailbirds.on_command(serial, &data, now)?,
                item::MARSHMALLOW => {
                    self.marshmallows.on_command(serial, &data, now)?;
                    Vec::new()
                }
                item::SCP1509 => self.scp1509s.on_command(serial, &data, now)?,
                _ => Vec::new(),
            }
        };
        self.push_effects(conn, serial, item_type, effects);
        Ok(())
    }

    /// The frame update of firearms in hand.
    pub fn update(&mut self, now: f64) {
        self.update_with_transmitters(now, std::iter::empty());
    }

    pub(crate) fn update_with_transmitters(
        &mut self,
        now: f64,
        transmitters: impl Iterator<Item = ConnectionId>,
    ) {
        self.update_with_contexts(now, transmitters, |_| OwnerContext::default());
    }

    pub(crate) fn update_with_contexts(
        &mut self,
        now: f64,
        transmitters: impl Iterator<Item = ConnectionId>,
        context_of: impl Fn(ConnectionId) -> OwnerContext,
    ) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::INVENTORY);
        let mut transmitting = std::mem::take(&mut self.update_transmitting);
        transmitting.clear();
        transmitting.extend(transmitters.filter(|c| self.radio_usable(*c)));
        let dt = (now - self.last_now).max(0.0) as f32;
        // Rebuild once per update: both the radio battery and firearm instance passes need to
        // know who holds a serial. Per-inventory state is mutable, so caching across ticks would
        // need invalidation on every add, drop, transfer and role change; rebuilding is cheaper
        // and keeps the index correct by construction.
        self.update_owner.clear();
        for (&conn, p) in &self.players {
            for (serial, _) in &p.items {
                // Serials are unique in normal play; keep the first owner if a corrupt
                // inventory ever contains a duplicate, like the previous `find_map` did.
                self.update_owner.entry(*serial).or_insert(conn);
            }
        }
        let mut drained_radios: Vec<(ConnectionId, u16, u8)> = Vec::new();
        for (&serial, radio) in &mut self.radios {
            if !radio.enabled {
                continue;
            }
            let owner = self.update_owner.get(&serial).copied();
            let costs = if owner.is_some_and(|c| transmitting.contains(&c)) {
                &self.data.radio_talking_costs
            } else {
                &self.data.radio_idle_costs
            };
            let cost = costs.get(radio.range as usize).copied().unwrap_or(0.0);
            radio.battery = (radio.battery
                - dt * cost / 6000.0 * if owner.is_some() { 0.5 } else { 1.0 })
            .max(0.0);
            if radio.battery == 0.0 {
                radio.enabled = false;
                if owner.is_none() {
                    self.depleted_world_radios.push(serial);
                }
                if let Some(owner) = owner
                    && owner >= 0
                {
                    drained_radios.push((owner, serial, radio.range));
                }
            }
        }
        for (conn, serial, range) in drained_radios {
            self.pending_item_events
                .push(PendingItemEvent::RadioToggled {
                    conn,
                    serial,
                    enabled: false,
                    range: i32::from(range),
                });
        }
        self.last_now = now;
        for (&conn, p) in &mut self.players {
            p.owner_context = context_of(conn);
        }
        // Reuse the serial scratch instead of allocating a sorted Vec every tick. Only serials
        // `always_update_needed` produces or mutates are visited; `AlwaysUpdate` is a no-op for
        // every other serial, and emission order among working serials is unchanged (sorted).
        self.firearms
            .always_update_serials_into(&mut self.update_serials);
        // Reuse one effects scratch across serials instead of allocating a `Vec` per serial.
        let mut effects = std::mem::take(&mut self.update_effects);
        for i in 0..self.update_serials.len() {
            let serial = self.update_serials[i];
            let owner = self.update_owner.get(&serial).copied();
            let ctx = owner.map_or_else(OwnerContext::default, &context_of);
            let item_type = self.firearms.get(serial).map_or(-1, |f| f.item_type);
            effects.clear();
            self.firearms
                .always_update_into(serial, &ctx, dt, now, &mut effects);
            self.push_effects_iter(
                owner.unwrap_or(sl_net::world::HOST_CONNECTION),
                serial,
                item_type,
                effects.drain(..),
            );
        }
        self.update_held.clear();
        self.update_held.extend(
            self.players
                .iter()
                .filter_map(|(c, p)| {
                    p.items
                        .iter()
                        .find(|(s, _)| *s == p.current && p.current != 0)
                        .map(|(s, t)| (*c, *s, *t))
                })
                .filter(|(_, _, t)| self.firearms.is_firearm(*t)),
        );
        for i in 0..self.update_held.len() {
            let (conn, serial, item_type) = self.update_held[i];
            let ctx = context_of(conn);
            let Some(inv) = self.players.get_mut(&conn) else {
                continue;
            };
            let ads_before = self.firearms.get(serial).map(|f| f.inaccuracy.ads_target());
            effects.clear();
            self.firearms
                .update_with_context_into(serial, inv, &ctx, now, &mut effects);
            if let Some(before) = ads_before
                && let Some(after) = self.firearms.get(serial).map(|f| f.inaccuracy.ads_target())
                && before != after
            {
                effects.push(Effect::AdsChanged(after));
            }
            self.push_effects_iter(conn, serial, item_type, effects.drain(..));
        }
        self.update_effects = effects;
        self.update_transmitting = transmitting;
    }

    pub fn command_hash() -> u16 {
        function_hash(CMD_SELECT_ITEM)
    }

    /// `ItemSerialGenerator.GenerateNext`.
    pub fn next_serial(&mut self) -> u16 {
        // After wrap, skip serials still owned by carried items, live custom instances or
        // pickups on the ground so a new allocation cannot alias any of them.
        for _ in 0..66000 {
            if self.serial > 65000 {
                self.serial = 0;
            }
            self.serial += 1;
            if self.custom_items.type_id_of(self.serial).is_none()
                && !self.contains_serial(self.serial)
                && !self.pickup_serials.contains(&self.serial)
            {
                return self.serial;
            }
        }
        0
    }

    /// `ServerAddItem(itemType, ItemAddReason.Scp2536, 0)` for a gift, plus its reserve ammo
    /// (`Scp2536Utils.GrantAmmoReward`: one magazine of the firearm's primary ammo).
    #[allow(clippy::too_many_arguments)]
    pub fn add_gift_item(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<u16> {
        let serial = self.add_item(conn, item_type, AddReason::Scp2536)?;
        if let Some(template) = self.firearms.templates.get(item_type) {
            let code = self.firearms.get(serial).map_or(0, |f| f.code);
            let amount = template.ammo_max(code).max(0);
            if amount > 0 && template.ammo_type >= 0 {
                self.players
                    .entry(conn)
                    .or_default()
                    .add_ammo(template.ammo_type, amount);
            }
        }
        self.send(conn, players, world, server, now);
        Some(serial)
    }

    pub fn items(&self, conn: ConnectionId) -> Vec<(u16, i32)> {
        self.players
            .get(&conn)
            .map(|p| p.items.clone())
            .unwrap_or_default()
    }

    /// Identity of a particular insertion, including when a serial is later reused.
    pub fn carried_items(&self, conn: ConnectionId) -> impl Iterator<Item = (u16, i32, u64)> + '_ {
        self.players.get(&conn).into_iter().flat_map(|inventory| {
            inventory
                .slots
                .iter()
                .flatten()
                .map(|entry| (entry.serial, entry.item_type, entry.generation))
        })
    }

    pub fn carries_generation(&self, conn: ConnectionId, serial: u16, generation: u64) -> bool {
        generation != 0
            && self
                .carried_items(conn)
                .any(|(s, _, g)| s == serial && g == generation)
    }

    pub fn carried_ammo(&self, conn: ConnectionId) -> &[(i32, u16)] {
        self.players
            .get(&conn)
            .map_or(&[], |inventory| &inventory.ammo)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_reserve_ammo(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        amount: u16,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if !self.is_ammo(item_type) || players.get(conn).is_none() {
            return false;
        }
        let current = self.reserve_ammo(conn, item_type);
        if amount > current && amount > self.ammo_limit(conn, item_type) {
            return false;
        }
        let Some(inventory) = self.players.get_mut(&conn) else {
            return false;
        };
        if amount != current {
            inventory.add_ammo(item_type, i32::from(amount) - i32::from(current));
            self.send(conn, players, world, server, now);
        }
        true
    }

    pub fn set_carried_magazine(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        generation: u64,
        rounds: i32,
    ) -> bool {
        if !self.carries_generation(conn, serial, generation) {
            return false;
        }
        let Some((kind, effect)) = self.firearms.set_magazine(serial, rounds) else {
            return false;
        };
        self.push_effects_iter(conn, serial, kind, [effect]);
        true
    }

    /// The connection holding a serial, if any.
    pub fn owner_of(&self, serial: u16) -> Option<ConnectionId> {
        self.players
            .iter()
            .find_map(|(&conn, p)| p.items.iter().any(|(s, _)| *s == serial).then_some(conn))
    }

    /// Whether the player carries an item of `item_type` (`UserInventory.Items.Any`).
    pub fn has_item(&self, conn: ConnectionId, item_type: i32) -> bool {
        self.players
            .get(&conn)
            .is_some_and(|p| p.items.iter().any(|&(_, t)| t == item_type))
    }

    pub(crate) fn item_by_serial(&self, conn: ConnectionId, serial: u16) -> Option<i32> {
        self.players
            .get(&conn)?
            .items
            .iter()
            .find_map(|&(id, item)| (id == serial).then_some(item))
    }

    /// `ReserveAmmoSync.UpdateDelta` / `SendAllToNewSpectator`: (owner, ammo type, reserve) of
    /// every owned firearm with a primary ammo container, in the owner's item order.
    pub fn reserve_ammo_entries(&self) -> Vec<(ConnectionId, i32, u16)> {
        let mut out = Vec::new();
        for (conn, inv) in &self.players {
            for (serial, _) in &inv.items {
                let Some(ammo_type) = self.firearms.reserve_ammo_type(*serial) else {
                    continue;
                };
                out.push((*conn, ammo_type, inv.ammo(ammo_type)));
            }
        }
        out.sort_unstable_by_key(|(conn, _, _)| *conn);
        out
    }

    pub(crate) fn ammo_entries(&self, conn: ConnectionId) -> Vec<(i32, u16)> {
        self.players
            .get(&conn)
            .map_or_else(Vec::new, |p| p.ammo.clone())
    }

    pub fn on_disconnected(&mut self, conn: ConnectionId) {
        self.outbox.retain(|o| o.owner != conn);
        // Drop queued plugin events for the departed connection so a later
        // drain cannot attribute them to a reused connection ID.
        self.pending_item_events.retain(|event| match event {
            PendingItemEvent::PickedUp { conn: c, .. }
            | PendingItemEvent::Dropped { conn: c, .. }
            | PendingItemEvent::Selected { conn: c, .. }
            | PendingItemEvent::Removed { conn: c, .. }
            | PendingItemEvent::AttachmentChanged { conn: c, .. }
            | PendingItemEvent::RadioToggled { conn: c, .. } => *c != conn,
        });
        self.pending_item_uses.retain(|event| event.conn != conn);
        if let Some(p) = self.players.remove(&conn) {
            for (s, t) in p.items {
                if s == p.current {
                    let effects = self.holster_effects(conn, s, t);
                    self.push_effects(conn, s, t, effects);
                }
                self.destroy_item_state(s);
            }
        }
        self.card_owners.remove(&conn);
        self.card_roles.remove(&conn);
        self.card_owners.remove(&conn);
        self.card_roles.remove(&conn);
        self.preferences.remove(&conn);
        self.radio_sent.remove(&conn);
        self.armor_sent.remove(&conn);
        self.scp1344_wearers.remove(&conn);
        self.scp268_wearers.remove(&conn);
        self.dirty_capacity.remove(&conn);
    }

    /// Permissions of a live ground pickup, not those of its thrower.
    pub(crate) fn thrown_keycard_permissions(&self, item_type: i32, serial: u16) -> Option<u16> {
        if !self.pickup_serials.contains(&serial)
            || !self.data.keycard_throw_open.contains(&item_type)
            || self.data.single_use_keycards.contains_key(&item_type)
        {
            return None;
        }
        if self
            .keycard_details(item_type)
            .is_some_and(|details| details.iter().any(|d| d.ends_with("CustomPermsDetail")))
        {
            return self
                .card_states
                .get(&serial)
                .map(|(permissions, _)| *permissions);
        }
        self.data.keycard_permissions.get(&item_type).copied()
    }

    /// The door permissions the player holds: those of the keycard in hand
    /// (`DoorPermissionsPolicy.CheckPermissions` via `CurInstance`).
    pub fn held_permissions(&self, conn: ConnectionId) -> u16 {
        self.held_permissions_for(conn, None)
    }

    /// `KeycardItem.GetPermissions` for the held card. `target_open` is the interacting
    /// `DoorVariant.TargetState` (`Some(true)` means the player is closing an open door);
    /// `None` covers requesters that are not doors, such as generators and locker chambers.
    pub fn held_permissions_for(&self, conn: ConnectionId, target_open: Option<bool>) -> u16 {
        let Some(p) = self.players.get(&conn) else {
            return 0;
        };
        let Some(&(serial, t)) = p
            .items
            .iter()
            .find(|(s, _)| *s == p.current && p.current != 0)
        else {
            return 0;
        };
        if t == item::MARSHMALLOW {
            // `MarshmallowItem.GetPermissions`: only an evil marshmallow is an
            // `IDoorPermissionProvider`, and it grants exactly `ScpOverride`.
            return if self
                .marshmallows
                .get(serial)
                .is_some_and(|instance| instance.evil)
            {
                crate::doors::permission::SCP_OVERRIDE
            } else {
                0
            };
        }
        if let Some(card) = self.data.single_use_keycards.get(&t) {
            // `SingleUseKeycardItem.GetPermissions`: a used card grants nothing, and with
            // `_allowClosingDoors == false` it cannot close a door that is currently open.
            if self.single_use.contains_key(&serial)
                || (!card.allow_closing_doors && target_open == Some(true))
            {
                return 0;
            }
            return card.permissions;
        }
        // Only CustomPermsDetail uses serial-scoped permissions. A predefined card uses
        // its own template even if this serial still has a cached keycard display payload.
        if self
            .keycard_details(t)
            .is_some_and(|details| details.iter().any(|d| d.ends_with("CustomPermsDetail")))
            && let Some((permissions, _)) = self.card_states.get(&serial)
        {
            return *permissions;
        }
        self.data.keycard_permissions.get(&t).copied().unwrap_or(0)
    }

    /// `SingleUseKeycardItem.AlwaysUpdate`: count down a consumed pass and remove it when the
    /// timer expires or when it leaves the owner's hands.
    #[allow(clippy::too_many_arguments)]
    pub fn expire_single_use_keycards(
        &mut self,
        dt: f32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let mut remove = std::collections::HashSet::new();
        for (&serial, remaining) in &mut self.single_use {
            *remaining -= dt.max(0.0);
            if *remaining <= 0.0 {
                remove.insert(serial);
            }
        }
        for &serial in self.single_use.keys() {
            let owner = self
                .players
                .iter()
                .find_map(|(&conn, p)| p.items.iter().any(|(s, _)| *s == serial).then_some(conn));
            match owner {
                None => {
                    remove.insert(serial);
                }
                Some(conn) if self.players.get(&conn).is_some_and(|p| p.current != serial) => {
                    remove.insert(serial);
                }
                Some(_) => {}
            }
        }
        for serial in remove {
            let owner = self
                .players
                .iter()
                .find_map(|(&conn, p)| p.items.iter().any(|(s, _)| *s == serial).then_some(conn));
            let Some(conn) = owner else {
                self.single_use.remove(&serial);
                continue;
            };
            self.consume(conn, serial, players, world, server, now);
        }
    }

    /// `ServerGrantLoadout` on a role change: the inventory is reset, then the role's ammo and
    /// items are added and sent to the owner.
    pub fn grant_loadout(
        &mut self,
        conn: ConnectionId,
        r: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.grant_loadout_inner(conn, r, true, false, players, world, server, now);
    }

    /// `GiveLoadoutCommand` → `ServerGrantLoadout(target, role, resetInventory)`: with reset,
    /// every item and the reserve ammo go first; without it, the loadout is added on top.
    #[allow(clippy::too_many_arguments)]
    pub fn grant_loadout_admin(
        &mut self,
        conn: ConnectionId,
        r: i8,
        reset_inventory: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.grant_loadout_inner(conn, r, reset_inventory, false, players, world, server, now);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn grant_loadout_with_reserve(
        &mut self,
        conn: ConnectionId,
        r: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        keep_reserve: bool,
    ) {
        self.grant_loadout_inner(conn, r, true, keep_reserve, players, world, server, now);
    }

    #[allow(clippy::too_many_arguments)]
    fn grant_loadout_inner(
        &mut self,
        conn: ConnectionId,
        r: i8,
        reset_inventory: bool,
        keep_reserve: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let (items, ammo) = loadout(r);
        let old = if reset_inventory {
            self.players.remove(&conn).unwrap_or_default()
        } else {
            PlayerInventory::default()
        };
        let discarded_current = old
            .items
            .iter()
            .find(|(s, _)| *s == old.current)
            .map(|(s, t)| (*s, *t));
        for (s, t) in old.items {
            if s == old.current {
                let effects = self.holster_effects(conn, s, t);
                self.push_effects(conn, s, t, effects);
            }
            self.destroy_item_state(s);
            self.pending_item_events.push(PendingItemEvent::Removed {
                conn,
                serial: s,
                item_type: t,
                cause: item_event::REMOVED_LOADOUT_RESET,
            });
        }
        if let Some((previous_serial, previous_type)) = discarded_current {
            self.pending_item_events.push(PendingItemEvent::Selected {
                conn,
                previous_serial,
                previous_type,
                serial: 0,
                item_type: -1,
            });
        }
        // Ammo first: starting firearms load their magazine from it. A full reset creates a
        // fresh dictionary; a non-reset grant keeps the existing entries and their free slots.
        let mut replacement = if reset_inventory {
            PlayerInventory::default()
        } else {
            self.players.remove(&conn).unwrap_or_default()
        };
        if keep_reserve {
            replacement.ammo = old.ammo;
        }
        for &(item_type, count) in ammo {
            replacement.add_ammo(item_type, count.into());
        }
        self.players.insert(conn, replacement);
        for &t in items {
            self.add_item(conn, t, AddReason::StartingItem);
        }
        // `Scp127TierManagerModule` and `Scp127VoiceLineManagerModule.OnAdded`: a starting
        // SCP-127 belongs to this player.
        if players.get(conn).is_some() {
            let serials: Vec<u16> = self
                .players
                .get(&conn)
                .map(|p| {
                    p.items
                        .iter()
                        .filter(|(_, t)| *t == item::GUN_SCP127)
                        .map(|(s, _)| *s)
                        .collect()
                })
                .unwrap_or_default();
            let ctx = self.scp127_owner_context(conn, players);
            for serial in serials {
                let effects = self.firearms.set_scp127_owner(serial, &ctx);
                self.push_effects(conn, serial, item::GUN_SCP127, effects);
            }
        }
        if old.current != 0 {
            self.set_current(conn, 0, -1, players, world);
        }
        self.send(conn, players, world, server, now);
    }

    /// `RemoveItemCommand.RemoveItem`: one item of `item_type`, or an ammo drop's amount.
    pub fn remove_item(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        players: &Players,
        world: &mut World,
    ) -> bool {
        if self.is_ammo(item_type) {
            let amount = self.ammo_drop_amount(item_type);
            if let Some(p) = self.players.get_mut(&conn)
                && let Some((_, count)) = p.ammo.iter_mut().find(|(t, _)| *t == item_type)
            {
                *count = count.saturating_sub(amount);
            }
            self.dirty_capacity.insert(conn);
            return true;
        }
        let Some((serial, current)) = self.players.get(&conn).and_then(|p| {
            p.items
                .iter()
                .find(|(_, t)| *t == item_type)
                .map(|s| (s.0, p.current))
        }) else {
            return false;
        };
        let effects = self.holster_effects(conn, serial, item_type);
        self.push_effects(conn, serial, item_type, effects);
        self.destroy_item_state(serial);
        if current == serial {
            self.set_current(conn, 0, -1, players, world);
        }
        if let Some(p) = self.players.get_mut(&conn) {
            p.remove_item(serial);
        }
        self.dirty_capacity.insert(conn);
        self.pending_item_events.push(PendingItemEvent::Removed {
            conn,
            serial,
            item_type,
            cause: item_event::REMOVED_ADMIN,
        });
        true
    }

    /// Removes one held item by serial (`ServerRemoveItem` funnel). Used by
    /// custom-item destruction; the removal reason distinguishes it from
    /// admin removal in plugin events.
    pub fn remove_item_by_serial(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(item_type) = self.item_by_serial(conn, serial) else {
            return false;
        };
        let current = self.current(conn).map(|(s, _)| s);
        let effects = self.holster_effects(conn, serial, item_type);
        self.push_effects(conn, serial, item_type, effects);
        self.destroy_item_state(serial);
        if current == Some(serial) {
            self.set_current(conn, 0, -1, players, world);
        }
        if let Some(p) = self.players.get_mut(&conn) {
            p.remove_item(serial);
        }
        self.dirty_capacity.insert(conn);
        self.send(conn, players, world, server, now);
        self.pending_item_events.push(PendingItemEvent::Removed {
            conn,
            serial,
            item_type,
            cause: item_event::REMOVED_CUSTOM_DESTROY,
        });
        true
    }

    /// `ServerRemoveItem` for every item, then `ReserveAmmo.Clear()` (the `strip` command).
    pub fn clear(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(old) = self.players.get(&conn).cloned() else {
            return;
        };
        for (serial, item_type) in &old.items {
            let effects = self.holster_effects(conn, *serial, *item_type);
            self.push_effects(conn, *serial, *item_type, effects);
            self.destroy_item_state(*serial);
            self.pending_item_events.push(PendingItemEvent::Removed {
                conn,
                serial: *serial,
                item_type: *item_type,
                cause: item_event::REMOVED_STRIP,
            });
        }
        if old.current != 0 {
            self.set_current(conn, 0, -1, players, world);
        }
        if let Some(p) = self.players.get_mut(&conn) {
            p.clear_items();
            p.ammo.clear();
        }
        self.dirty_capacity.insert(conn);
        self.send(conn, players, world, server, now);
    }

    fn set_current(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        item_type: i32,
        players: &Players,
        world: &mut World,
    ) {
        if let Some(p) = self.players.get_mut(&conn) {
            p.current = serial;
        }
        let Some(handle) = players.get(conn) else {
            return;
        };
        if let Some(object) = world.get_mut(handle.net_id) {
            let _ = players.factory.set(
                object,
                INVENTORY,
                "CurItem",
                json!({ "TypeId": item_type, "SerialNumber": serial }),
            );
        }
    }

    /// `TargetRefreshItems` and `TargetRefreshAmmo` to the owner.
    pub(crate) fn send(
        &self,
        conn: ConnectionId,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let (Some(handle), Some(component), Some(inv)) = (
            players.get(conn),
            players.factory.component_index(INVENTORY),
            self.players.get(&conn),
        ) else {
            return;
        };
        let mut items = NetworkWriter::new();
        items.write_array_len(Some(inv.items.len()));
        for (serial, t) in &inv.items {
            // ItemIdentifier: ItemType (written as an int), serial.
            items.write_i32(*t).write_u16(*serial);
        }
        let mut ammo = NetworkWriter::new();
        let keys: Vec<u8> = inv.ammo.iter().map(|(t, _)| *t as u8).collect();
        ammo.write_bytes_and_size(Some(&keys));
        ammo.write_array_len(Some(inv.ammo.len()));
        for (_, n) in &inv.ammo {
            ammo.write_u16(*n);
        }
        for (signature, payload) in [(TARGET_REFRESH_ITEMS, items), (TARGET_REFRESH_AMMO, ammo)] {
            let call = RemoteCall {
                net_id: handle.net_id,
                component_index: component,
                function_hash: function_hash(signature),
                payload: payload.into_bytes(),
            };
            world.send_target_rpc(server, call, Some(conn), RELIABLE, now);
        }
        if let Some(serial) = self.candy_bag(conn) {
            self.send_candies(conn, serial, server, now);
        }
    }

    /// `CmdSelectItem(serial)` → `ServerSelectItem`.
    pub fn select(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
    ) -> Option<(u16, i32)> {
        let mut r = NetworkReader::new(payload);
        let serial = r.read_u16().ok()?;
        if r.remaining() != 0 {
            return None;
        }
        self.select_serial(conn, serial, players, world)
    }

    /// `CmdConfirmAcquisition(ushort[] itemSerials)`: the client created the item instances from
    /// `TargetRefreshItems` and asks the server to run each item's
    /// `IAcquisitionConfirmationTrigger.ServerConfirmAcqusition` once
    /// (`AcquisitionAlreadyReceived` guards repeats). Of the ported items four do anything:
    /// `RadioItem` sends its `RadioStatusMessage`, `Scp330Bag` refreshes the bag contents,
    /// `Firearm` resends its attachment code (`AttachmentCodeSync.ServerResendAttachmentCode`),
    /// and an evil Marshmallow re-sends its evil RPC. The other autosync items' confirmation is
    /// a no-op. A serial the sender does not own is skipped, like
    /// `UserInventory.Items.TryGetValue` failing. A malformed payload disconnects.
    pub fn confirm_acquisition(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let mut r = NetworkReader::new(payload);
        let Ok(Some(count)) = r.read_array_len() else {
            return false;
        };
        // More serials than an inventory can hold cannot all be owned; reject the message.
        if count > MAX_ITEMS {
            return false;
        }
        let mut serials = Vec::with_capacity(count);
        for _ in 0..count {
            let Ok(serial) = r.read_u16() else {
                return false;
            };
            serials.push(serial);
        }
        if r.remaining() != 0 {
            return false;
        }
        for serial in serials {
            let Some(item_type) = self.item_by_serial(conn, serial) else {
                continue;
            };
            if !self.acquisition_confirmed.insert(serial) {
                continue; // AcquisitionAlreadyReceived
            }
            match item_type {
                item::RADIO => {
                    // RadioItem.ServerConfirmAcqusition → SendStatusMessage (SendToReady).
                    if let (Some(state), Some(handle)) =
                        (self.radios.get(&serial), players.get(conn))
                    {
                        self.item_messages.push(state.message(handle.net_id));
                    }
                }
                item::SCP330 => {
                    // Scp330Bag.ServerConfirmAcqusition → ServerRefreshBag: the contents to the
                    // owner, or ServerRemoveSelf when the bag is empty.
                    match self.candy_bags.get(&serial) {
                        Some(list) if !list.is_empty() => {
                            self.send_candies(conn, serial, server, now);
                        }
                        _ => self.consume(conn, serial, players, world, server, now),
                    }
                }
                item::MARSHMALLOW => {
                    // MarshmallowItem.ServerConfirmAcqusition: evil is a client-only flag, so
                    // a late instance of an evil marshmallow is told about it here.
                    if self
                        .marshmallows
                        .get(serial)
                        .is_some_and(|instance| instance.evil)
                    {
                        self.push_effects(
                            conn,
                            serial,
                            item_type,
                            vec![Effect::SerialRpc {
                                serial,
                                item_type,
                                to: crate::firearms::To::All,
                                payload: vec![crate::marshmallow::msg::EVIL],
                            }],
                        );
                    }
                }
                _ if self.firearms.is_firearm(item_type) => {
                    // Firearm.ServerConfirmAcqusition → ServerResendAttachmentCode.
                    if let Some(code) = self.firearms.attachment_code(serial) {
                        self.push_effects(
                            conn,
                            serial,
                            item_type,
                            vec![Effect::AttachmentCode(code)],
                        );
                    }
                }
                _ => {}
            }
        }
        true
    }

    /// `ServerSelectItem(serial)`.
    pub fn select_serial(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
    ) -> Option<(u16, i32)> {
        let p = self.players.get(&conn)?;
        if serial == p.current || self.blocked_equips.contains(&serial) {
            return None;
        }
        let previous = self.current(conn);
        if previous.is_some_and(|(s, _)| !self.allow_holster(s)) {
            return None;
        }
        let next = if serial == 0 {
            None
        } else {
            Some(*p.items.iter().find(|(s, _)| *s == serial)?)
        };
        if next.is_some_and(|(_, t)| self.is_armor(t) || self.is_ammo(t)) {
            return None;
        }
        // OnHolstered, then OnEquipped.
        if let Some((s, t)) = previous {
            let effects = self.holster_effects(conn, s, t);
            self.push_effects(conn, s, t, effects);
        }
        let result = match next {
            None => {
                self.set_current(conn, 0, -1, players, world);
                Some((0, -1))
            }
            Some((s, t)) => {
                if is_light(t) {
                    self.lights.insert(s, true);
                    self.item_messages
                        .push(crate::item_states::light_message(s, true));
                }
                self.set_current(conn, s, t, players, world);
                let effects = self.equip_effects(conn, s, t, self.last_now);
                self.push_effects(conn, s, t, effects);
                Some((s, t))
            }
        };
        if let Some((serial, item_type)) = result {
            self.pending_item_events.push(PendingItemEvent::Selected {
                conn,
                previous_serial: previous.map_or(0, |(s, _)| s),
                previous_type: previous.map_or(-1, |(_, t)| t),
                serial,
                item_type,
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_wrap_skips_live_ordinary_carried_item() {
        let mut inv = Inventories::new(ItemData::default());
        inv.players.insert(1, PlayerInventory::default());
        inv.players.insert(2, PlayerInventory::default());
        let first = inv.add_item(1, item::COIN, AddReason::StartingItem).unwrap();
        assert_eq!(first, 1);

        // A carried item survives the ordinary bounded allocator's wrap.
        inv.serial = 65001;
        let second = inv
            .add_item(2, item::MEDKIT, AddReason::StartingItem)
            .unwrap();
        assert_eq!(second, 2);
        assert_ne!(second, 0);
        assert_eq!(inv.items(1), vec![(first, item::COIN)]);
        assert_eq!(inv.items(2), vec![(second, item::MEDKIT)]);
        assert_eq!(inv.owner_of(first), Some(1));
        assert_eq!(inv.owner_of(second), Some(2));

        // Once the first item is removed, its serial may be reused at wrap.
        assert!(inv.players.get_mut(&1).unwrap().remove_item(first));
        inv.serial = 65001;
        let reused = inv.add_item(1, item::COIN, AddReason::StartingItem).unwrap();
        assert_eq!(reused, first);
        assert_eq!(inv.owner_of(reused), Some(1));
    }

    #[test]
    fn thrown_card_requires_own_enabled_template_and_live_pickup_serial() {
        let mut data = ItemData::default();
        data.keycard_throw_open.insert(item::KEYCARD_O5);
        data.keycard_permissions.insert(item::KEYCARD_O5, 4);
        data.keycard_permissions.insert(item::KEYCARD_SCIENTIST, 1);
        let mut inventories = Inventories::new(data);
        assert!(
            inventories
                .thrown_keycard_permissions(item::KEYCARD_O5, 8)
                .is_none()
        );
        assert!(inventories.reserve_pickup_serial(8));
        assert_eq!(
            inventories.thrown_keycard_permissions(item::KEYCARD_O5, 8),
            Some(4)
        );
        assert!(
            inventories
                .thrown_keycard_permissions(item::KEYCARD_SCIENTIST, 8)
                .is_none()
        );
        inventories.release_pickup_serial(8);
        assert!(
            inventories
                .thrown_keycard_permissions(item::KEYCARD_O5, 8)
                .is_none()
        );
    }

    #[test]
    fn serial_reuse_does_not_transfer_keycard_permissions() {
        use crate::doors::permission;

        let mut data = ItemData::default();
        data.keycard_details
            .insert(item::KEYCARD_O5, vec!["PredefinedPermsDetail".into()]);
        data.keycard_permissions
            .insert(item::KEYCARD_O5, permission::CONTAINMENT_LEVEL_THREE);
        data.keycard_permissions
            .insert(item::KEYCARD_SCIENTIST, permission::CONTAINMENT_LEVEL_ONE);
        let mut inv = Inventories::new(data);
        inv.players.insert(1, PlayerInventory::default());
        let players = Players::test_roster(&[(1, 10)]);
        let mut world = World::new();

        let serial = inv
            .add_item(1, item::KEYCARD_O5, AddReason::StartingItem)
            .unwrap();
        inv.players.get_mut(&1).unwrap().current = serial;
        assert_eq!(inv.held_permissions(1), permission::CONTAINMENT_LEVEL_THREE);
        assert!(inv.remove_item(1, item::KEYCARD_O5, &players, &mut world));

        inv.serial = 65001;
        let scientist = inv
            .add_item(1, item::KEYCARD_SCIENTIST, AddReason::StartingItem)
            .unwrap();
        assert_eq!(scientist, serial);
        inv.players.get_mut(&1).unwrap().current = scientist;
        assert_eq!(inv.held_permissions(1), permission::CONTAINMENT_LEVEL_ONE);
        assert!(inv.remove_item(1, item::KEYCARD_SCIENTIST, &players, &mut world));

        inv.serial = 65001;
        let coin = inv
            .add_item(1, item::COIN, AddReason::StartingItem)
            .unwrap();
        assert_eq!(coin, serial);
        inv.players.get_mut(&1).unwrap().current = coin;
        assert_eq!(inv.held_permissions(1), 0);
    }

    #[test]
    fn pickup_serial_reservation_rejects_zero_and_duplicate_and_releases_idempotently() {
        let mut inv = Inventories::new(ItemData::default());
        assert!(!inv.reserve_pickup_serial(0));
        assert!(inv.pickup_serials.is_empty());

        assert!(inv.reserve_pickup_serial(42));
        assert!(!inv.reserve_pickup_serial(42));

        // The allocator skips the reserved serial.
        inv.serial = 41;
        assert_eq!(inv.next_serial(), 43);

        inv.release_pickup_serial(42);
        // Release is idempotent, and 0 is never reserved.
        inv.release_pickup_serial(42);
        inv.release_pickup_serial(0);

        inv.serial = 41;
        assert_eq!(inv.next_serial(), 42);
    }

    #[test]
    fn serial_space_exhaustion_returns_zero_and_add_item_fails_closed() {
        let mut inv = Inventories::new(ItemData::default());
        inv.players.insert(1, PlayerInventory::default());
        for serial in 1..=65001 {
            assert!(inv.reserve_pickup_serial(serial));
        }
        assert_eq!(inv.next_serial(), 0);
        assert_eq!(inv.add_item(1, item::COIN, AddReason::StartingItem), None);

        // Releasing one serial makes exactly that serial allocatable again.
        inv.release_pickup_serial(65001);
        inv.serial = 65001;
        assert_eq!(inv.next_serial(), 65001);
    }

    #[test]
    fn collect_pickup_releases_floor_reservation() {
        let mut data = ItemData::default();
        data.categories.insert(item::MEDKIT, category::MEDICAL);
        let mut inv = Inventories::new(data);
        inv.players.insert(1, PlayerInventory::default());
        let players = Players::test_roster(&[(1, 10)]);
        let world = World::new();
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());

        assert!(inv.reserve_pickup_serial(9));
        assert!(inv.collect_tracked(
            1,
            9,
            item::MEDKIT,
            false,
            &players,
            &world,
            &mut server,
            0.0,
            77,
            0,
        ));
        assert!(!inv.pickup_serials.contains(&9));
        assert_eq!(inv.items(1), vec![(9, item::MEDKIT)]);
    }

    #[test]
    fn ordinary_inventory_drop_allows_active_microhid_without_allowing_item_switch() {
        let mut data = ItemData::default();
        data.categories.insert(item::MICRO_HID, category::SPECIAL_WEAPON);
        let mut inv = Inventories::new(data);
        inv.players.insert(
            1,
            PlayerInventory {
                items: vec![(7, item::MICRO_HID)],
                current: 7,
                ..Default::default()
            },
        );
        let mut hid = crate::microhid::Instance::default();
        hid.equipped = true;
        hid.phase = crate::microhid::phase::WINDING_UP;
        inv.microhids.instances.insert(7, hid);
        let players = Players::test_roster(&[(1, 10)]);
        let mut world = World::new();
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());

        assert!(!inv.allow_holster(7));
        assert!(inv.allow_dropping(7));
        assert_eq!(
            inv.release_item(1, 7, &players, &mut world, &mut server, 0.0, item_event::DROP_SCP914),
            None
        );
        assert_eq!(
            inv.release_item(1, 7, &players, &mut world, &mut server, 0.0, item_event::DROP_VOLUNTARY),
            Some(item::MICRO_HID)
        );
        assert!(inv.items(1).is_empty());
        assert_eq!(inv.current(1), None);
        let dropped = inv.microhids.get(7).unwrap();
        assert_eq!(dropped.phase, crate::microhid::phase::WINDING_DOWN);
        assert!(!dropped.equipped);
    }

    #[test]
    fn candy_bag_does_not_count_toward_category_overflow() {
        let mut data = ItemData::default();
        // PB2 item catalog category for the candy bag and other SCP items.
        for item_type in [item::SCP330, item::SCP500, item::SCP268, item::SCP207] {
            data.categories.insert(item_type, category::SCP_ITEM);
        }
        let mut inv = Inventories::new(data);
        inv.players.insert(
            1,
            PlayerInventory {
                items: vec![(1, item::SCP500), (2, item::SCP330), (3, item::SCP268)],
                ..Default::default()
            },
        );
        inv.dirty_capacity.insert(1);
        assert!(inv.take_capacity_overflow()[0].1.is_empty());
        inv.players.get_mut(&1).unwrap().items.push((4, item::SCP207));
        inv.dirty_capacity.insert(1);
        assert_eq!(inv.take_capacity_overflow()[0].1, [4]);
    }

    #[test]
    fn coin_primary_action_and_usage_blocks_do_not_consume_flip_cooldown() {
        let mut inv = Inventories::new(ItemData::default());
        inv.players.insert(
            1,
            PlayerInventory {
                items: vec![(7, item::COIN)],
                current: 7,
                ..Default::default()
            },
        );
        let mut cmd = NetworkWriter::new();
        crate::firearms::write_autosync(&mut cmd, 7, item::COIN, &[]);
        for ctx in [
            OwnerContext { item_primary_action_blocked: true, ..Default::default() },
            OwnerContext { item_usage_blocked: true, ..Default::default() },
        ] {
            inv.on_autosync_with_context(1, cmd.as_bytes(), &ctx, 1.0).unwrap();
            assert!(inv.take_outbox().is_empty());
            assert!(!inv.coin_flips.contains_key(&7));
        }
        inv.on_autosync(1, cmd.as_bytes(), 1.1).unwrap();
        assert_eq!(inv.take_outbox().len(), 1);
    }

    #[test]
    fn tape_primary_action_block_matches_pb2() {
        let mut inv = Inventories::new(ItemData::default());
        inv.players.insert(
            1,
            PlayerInventory {
                items: vec![(7, item::SCP1507_TAPE)],
                current: 7,
                ..Default::default()
            },
        );
        let mut cmd = NetworkWriter::new();
        cmd.write_u16(7)
            .write_u8(item::SCP1507_TAPE as u8)
            .write_u8(0);
        // `TapeItem.ServerProcessCmd`: `!base.Owner.HasBlock(BlockedInteraction.ItemPrimaryAction)`.
        let blocked = OwnerContext {
            item_primary_action_blocked: true,
            ..Default::default()
        };
        assert!(
            inv.on_autosync_with_context(1, cmd.as_bytes(), &blocked, 1.0)
                .is_ok()
        );
        assert!(inv.take_tape_requests().is_empty());
        assert!(!inv.tape_uses.contains_key(&7));
        // The same command starts the tape use when the primary action is not blocked.
        assert!(
            inv.on_autosync_with_context(1, cmd.as_bytes(), &OwnerContext::default(), 2.0)
                .is_ok()
        );
        assert_eq!(inv.take_tape_requests(), vec![(1, 7)]);
        assert!(inv.tape_uses.contains_key(&7));
        // A second command while `_using` is set is ignored even without a block.
        assert!(
            inv.on_autosync_with_context(1, cmd.as_bytes(), &OwnerContext::default(), 3.0)
                .is_ok()
        );
        assert!(inv.take_tape_requests().is_empty());
    }

    #[test]
    fn removed_dictionary_slots_are_reused_in_lifo_order() {
        let mut inventory = PlayerInventory::default();
        for serial in 1..=5 {
            inventory.insert_item(serial, item::COIN);
        }
        for serial in [1, 3, 5] {
            assert!(inventory.remove_item(serial));
        }
        for serial in 6..=8 {
            inventory.insert_item(serial, item::COIN);
        }
        assert_eq!(
            inventory.items.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
            [8, 2, 7, 4, 6]
        );
        inventory.clear_items();
        inventory.insert_item(9, item::COIN);
        assert_eq!(inventory.items, [(9, item::COIN)]);
    }

    #[test]
    fn carried_serial_gets_a_new_generation_on_reinsertion_and_reset() {
        let mut inventory = PlayerInventory::default();
        inventory.insert_item(25, item::MEDKIT);
        let first = inventory.slots[0].unwrap().generation;
        assert!(inventory.remove_item(25));
        inventory.insert_item(25, item::MEDKIT);
        let second = inventory.slots[0].unwrap().generation;
        inventory.clear_items();
        inventory.insert_item(25, item::MEDKIT);
        assert!(first != 0 && first < second && second < inventory.slots[0].unwrap().generation);
    }

    #[test]
    fn full_inventory_reset_keeps_dictionary_slots_valid() {
        let mut p = PlayerInventory::default();
        for serial in 0..3 {
            p.insert_item(serial, item::COIN);
        }
        assert_eq!(p.items, [(0, item::COIN), (1, item::COIN), (2, item::COIN)]);

        // A role change removes every item and grants a loadout again. The old free list may
        // already contain a hole; a full clear must still never insert past the entry array.
        assert!(p.remove_item(1));
        for round in 0..10 {
            p.clear_items();
            assert!(p.items.is_empty());
            for offset in 0..3 {
                p.insert_item(100 + round * 3 + offset, item::MEDKIT);
            }
            assert_eq!(p.items.len(), 3, "round {round}");
            assert!(p.free_slots.is_empty(), "round {round}");
        }
        // A fresh dictionary enumerates the new loadout in the order it was granted.
        assert_eq!(
            p.items.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
            [127, 128, 129]
        );
    }

    #[test]
    fn armor_downsides_are_scaled_for_civilians() {
        // Heavy armor: 1.2 stamina use, 1.125 for civilians.
        let heavy = ArmorMobility {
            stamina_use: 1.2,
            movement_speed: 1.0,
            civilian_downsides: 1.125,
        };
        let (use_guard, speed) = heavy.multipliers(crate::roles::team::FOUNDATION_FORCES);
        assert!((use_guard - 1.2).abs() < 1e-6 && speed == 1.0);
        let (use_d, _) = heavy.multipliers(crate::roles::team::CLASS_D);
        assert!((use_d - 1.225).abs() < 1e-6);
    }

    #[test]
    fn keycard_levels() {
        // Scientist: containment 2.
        assert_eq!(level_permissions(2, 0, 0), 16 | 32);
        // Guard: 1/1/1 → containment one, armory one, checkpoints and intercom.
        assert_eq!(level_permissions(1, 1, 1), 16 | 128 | 1 | 4);
        // O5: everything but SCP override.
        assert_eq!(
            level_permissions(3, 3, 3),
            16 | 32 | 64 | 128 | 256 | 512 | 1 | 4 | 2 | 8
        );
    }

    #[test]
    fn chaos_keycard_relays_snake_and_snapshots_the_visible_board() {
        let mut inv = Inventories::new(ItemData::default());
        let kind = item::KEYCARD_CHAOS_INSURGENCY;
        inv.players.insert(
            1,
            PlayerInventory {
                items: vec![(7, kind)],
                current: 7,
                ..Default::default()
            },
        );
        let reset = [0, 0, 11, 0, 0, 11, 7];
        let movement = [0, 2, 1, 0];
        let step = [0, 0, 1, 1, 0];
        for body in [&reset[..], &movement[..], &step[..]] {
            let mut cmd = NetworkWriter::new();
            crate::firearms::write_autosync(&mut cmd, 7, kind, body);
            inv.on_autosync(1, cmd.as_bytes(), 0.0).unwrap();
            let relayed = inv.take_outbox();
            assert_eq!(relayed.len(), 1);
            assert_eq!(relayed[0].serial, 7);
            assert!(matches!(&relayed[0].effect,
                Effect::Rpc { to: crate::firearms::To::All, payload } if payload == body
            ));
        }
        let (serial, item_type, snapshot) = inv.chaos_snake_snapshot().unwrap();
        assert_eq!((serial, item_type), (0, kind));
        // Full sync: custom headers, item serial, food flag, zero movement,
        // food cell, then the five remaining body cells after the first step.
        assert_eq!(snapshot, [0, 1, 7, 0, 2, 0, 0, 11, 7, 5, 9, 5, 8, 5, 7, 5, 6, 5, 5, 5]);

        inv.on_disconnected(1);
        assert_eq!(inv.chaos_snake_snapshot().unwrap().2, [0, 1]);
    }

    #[test]
    fn keycard_permission_feedback_uses_selected_serial_and_chaos_details() {
        use crate::doors::{PermissionFeedback, permission};
        use crate::firearms::To;
        let mut inv = Inventories::new(ItemData::default());
        inv.players.insert(
            1,
            PlayerInventory {
                items: vec![
                    (101, item::KEYCARD_SCIENTIST),
                    (102, item::KEYCARD_CHAOS_INSURGENCY),
                    (103, item::FLASHLIGHT),
                ],
                current: 101,
                ..Default::default()
            },
        );
        inv.card_inspections
            .insert(101, (item::KEYCARD_SCIENTIST, 1.0));
        let mut feedback = PermissionFeedback {
            required: permission::CONTAINMENT_LEVEL_ONE,
            success: true,
            requester: Some("Door_Test".into()),
        };
        inv.on_keycard_permission_used(1, &feedback);
        let messages = inv.take_outbox();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].serial, 101);
        assert!(
            matches!(&messages[0].effect, Effect::Rpc { to: To::All, payload } if payload == &[crate::keycards::autosync::ON_KEYCARD_USED, 1])
        );
        assert!(inv.keycard_inspect_snapshot().is_none());

        // A change of held item before another interaction selects the new card's serial.
        inv.players.get_mut(&1).unwrap().current = 102;
        feedback.success = false;
        inv.on_keycard_permission_used(1, &feedback);
        let messages = inv.take_outbox();
        assert_eq!(messages.len(), 2);
        assert!(messages.iter().all(|message| message.serial == 102));
        assert!(
            matches!(&messages[0].effect, Effect::Rpc { to: To::All, payload } if payload == &[crate::keycards::autosync::ON_KEYCARD_USED, 0])
        );
        let Effect::Rpc { payload, .. } = &messages[1].effect else {
            panic!("missing Chaos keycard detail RPC")
        };
        let mut reader = NetworkReader::new(payload);
        assert_eq!(reader.read_u8().unwrap(), crate::keycards::autosync::CUSTOM);
        assert_eq!(
            reader.read_u8().unwrap(),
            crate::keycards::chaos::USE_DETAILS
        );
        assert_eq!(reader.read_u16().unwrap(), feedback.required);
        assert_eq!(reader.read_string().unwrap().as_deref(), Some("Door_Test"));
        assert_eq!(reader.remaining(), 0);
        feedback.requester = None;
        inv.on_keycard_permission_used(1, &feedback);
        let messages = inv.take_outbox();
        assert_eq!(
            messages.len(),
            1,
            "do not invent an unavailable Chaos requester signature"
        );
        inv.players.get_mut(&1).unwrap().current = 103;
        inv.on_keycard_permission_used(1, &feedback);
        assert!(
            inv.take_outbox().is_empty(),
            "an unselected inventory card is not a provider"
        );
    }

    #[test]
    fn update_rebuilds_the_serial_owner_index_after_item_moves() {
        let mut inv = Inventories::new(ItemData::default());
        inv.players.insert(
            1,
            PlayerInventory {
                items: vec![(10, item::RADIO), (11, item::GUN_COM15)],
                current: 11,
                ..Default::default()
            },
        );
        inv.players.insert(2, PlayerInventory::default());
        inv.update(1.0);
        assert_eq!(inv.update_owner.get(&10), Some(&1));
        assert_eq!(inv.update_owner.get(&11), Some(&1));
        let peak_capacity = inv.update_owner.capacity();

        // Transfer one serial and remove the other. A cached index would be stale here.
        inv.players.get_mut(&1).expect("player 1").items.clear();
        inv.players
            .get_mut(&2)
            .expect("player 2")
            .items
            .push((10, item::RADIO));
        inv.update(2.0);
        assert_eq!(inv.update_owner.get(&10), Some(&2));
        assert_eq!(inv.update_owner.get(&11), None);
        assert!(
            inv.update_owner.capacity() >= peak_capacity,
            "scratch capacity is reused, not shrunk on every empty tick"
        );
    }

    #[test]
    fn dummy_usable_actions_follow_the_prefab_scripts() {
        // `UsableItem.PopulateDummyActions` is attached per prefab, not per medical config.
        let data = ItemData::parse(
            r#"{"items":[
                {"item_type":100,"script":"InventorySystem.Items.Usables.Scp207","category":8},
                {"item_type":101,"script":"InventorySystem.Items.Usables.Scp330.Scp330Bag","category":8},
                {"item_type":102,"script":"InventorySystem.Items.Firearms.Firearm","category":0}
            ]}"#,
        )
        .unwrap();
        assert!(data.is_usable(100));
        // The bag overrides the provider with its candy actions.
        assert!(!data.is_usable(101));
        assert!(!data.is_usable(102));
    }
}

#[test]
fn pb2_fox_pickup_requires_known_rarity_and_allowed_flags() {
    let mut data = ItemData::default();
    for (id, flags, rarity) in [
        (1, 8, 0),
        (2, 8, 1),
        (3, 8, 2),
        (4, 16, 0),
        (5, 32, 1),
        (6, 64, 0),
    ] {
        data.tiers.insert(id, flags);
        data.rarities.insert(id, rarity);
    }
    let inv = Inventories::new(data);
    for id in 1..=7 {
        assert_eq!(inv.scp953_can_pickup(id), id <= 2);
    }
}
