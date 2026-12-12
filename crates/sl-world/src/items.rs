//! Item templates: what `InventoryItemLoader.AvailableItems` holds on the server.
//!
//! Built from `data/world/items.json` (asset data, `tools/asset-extract`) and the item rules in
//! `data/schema/schema.json` (`tools/schema-extract`): how each item class computes its weight and
//! which holidays a holiday item belongs to.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

/// `ItemType.None`.
pub const ITEM_TYPE_NONE: i32 = -1;

/// `MapGeneration.Holidays.HolidayType`; 14.2.9 ships with `None`.
pub type HolidayType = i32;
pub const HOLIDAY_NONE: HolidayType = 0;

/// Weight of an item template in kilograms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ItemWeight {
    Known(f32),
    /// Firearms: template weight (`BaseWeight` plus default `ValidateAttachmentsCode(0)` slot
    /// attachments); equipped/dropped instances add their active attachment weights dynamically.
    Firearm {
        default_kg: f32,
    },
}

impl ItemWeight {
    /// Template weight in kilograms (`PickupSyncInfo(id, template.Weight)`).
    pub const fn kg(self) -> f32 {
        match self {
            Self::Known(w) => w,
            Self::Firearm { default_kg } => default_kg,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PickupTemplate {
    pub script: String,
    pub prefab: String,
    pub asset_id: Option<u32>,
    /// `AmmoPickup.SavedAmmo` of ammo pickups.
    pub saved_ammo: Option<u16>,
}

#[derive(Clone, Debug)]
pub struct ItemTemplate {
    pub item_type: i32,
    /// `ItemType` member name.
    pub name: String,
    pub script: String,
    pub prefab: String,
    pub category: i32,
    pub tier_flags: i32,
    pub weight: ItemWeight,
    pub pickup: Option<PickupTemplate>,
    /// `IHolidayItem.TargetHolidays`, for holiday items.
    pub holidays: Option<Vec<HolidayType>>,
    /// Scalar serialized fields of the item script (raw, for systems that need them).
    pub fields: BTreeMap<String, Value>,
}

impl ItemTemplate {
    /// `IHolidayItem.IsAvailable` on a release build: no holidays listed, or one of them active.
    pub fn is_available(&self, active_holiday: HolidayType) -> bool {
        match &self.holidays {
            None => true,
            Some(h) => h.is_empty() || h.contains(&active_holiday),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ItemDataError {
    #[error("cannot read {0}: {1}")]
    Io(String, std::io::Error),
    #[error("invalid json in {0}: {1}")]
    Json(String, serde_json::Error),
    #[error("{0}")]
    Invalid(String),
}

/// Every item template shipped with the game.
#[derive(Clone, Debug)]
pub struct ItemDatabase {
    /// In database order.
    pub templates: Vec<ItemTemplate>,
}

impl ItemDatabase {
    pub fn load(
        items_json: impl AsRef<Path>,
        schema_json: impl AsRef<Path>,
    ) -> Result<Self, ItemDataError> {
        let items: ItemsFile = read_json(items_json.as_ref())?;
        let schema: SchemaSubset = read_json(schema_json.as_ref())?;
        let type_names: HashMap<i64, String> = schema
            .enums
            .iter()
            .find(|e| e.name == "ItemType" || e.name.ends_with(".ItemType"))
            .map(|e| e.values.iter().map(|v| (v.value, v.name.clone())).collect())
            .unwrap_or_default();

        let templates = items
            .items
            .into_iter()
            .map(|raw| {
                let weight = weight(&raw, &schema)?;
                let holidays = holidays(&raw, &schema)?;
                Ok(ItemTemplate {
                    name: type_names
                        .get(&(raw.item_type as i64))
                        .cloned()
                        .unwrap_or_default(),
                    item_type: raw.item_type,
                    weight,
                    holidays,
                    pickup: raw.pickup.map(|p| PickupTemplate {
                        saved_ammo: p
                            .fields
                            .get("SavedAmmo")
                            .and_then(Value::as_u64)
                            .map(|v| v as u16),
                        script: p.script,
                        prefab: p.prefab,
                        asset_id: p.asset_id,
                    }),
                    script: raw.script,
                    prefab: raw.prefab,
                    category: raw.category,
                    tier_flags: raw.tier_flags,
                    fields: raw.fields,
                })
            })
            .collect::<Result<_, ItemDataError>>()?;
        Ok(Self { templates })
    }

    /// `InventoryItemLoader.AvailableItems`: templates sorted by item type, without `None` and
    /// without holiday items whose holidays are not active. (Item variants are not substituted;
    /// none apply outside holidays.)
    pub fn available(&self, active_holiday: HolidayType) -> BTreeMap<i32, &ItemTemplate> {
        let mut sorted: Vec<&ItemTemplate> = self.templates.iter().collect();
        sorted.sort_by_key(|t| t.item_type);
        let mut result = BTreeMap::new();
        for t in sorted {
            if t.item_type != ITEM_TYPE_NONE && t.is_available(active_holiday) {
                result.entry(t.item_type).or_insert(t);
            }
        }
        result
    }
}

/// `Weight` of a template, following the getter of its class.
fn weight(raw: &RawItem, schema: &SchemaSubset) -> Result<ItemWeight, ItemDataError> {
    let rule = schema
        .item_weights
        .get(&raw.script)
        .ok_or_else(|| ItemDataError::Invalid(format!("no weight rule for {}", raw.script)))?;
    let w = match rule.kind.as_str() {
        "constant" => rule
            .value
            .ok_or_else(|| invalid(raw, "constant without value"))?,
        "field" => {
            let field = rule
                .field
                .as_deref()
                .ok_or_else(|| invalid(raw, "field rule without field"))?;
            raw.fields
                .get(field)
                .and_then(Value::as_f64)
                .ok_or_else(|| invalid(raw, &format!("missing weight field {field}")))?
                as f32
        }
        "computed" => match rule.declared_in.as_str() {
            "InventorySystem.Items.Firearms.Firearm" => {
                return Ok(ItemWeight::Firearm {
                    default_kg: firearm_default_weight(raw)?,
                });
            }
            // 0.25f + (float)(int)SavedAmmo * 0.01f, evaluated the way Mono does (see `mono_float`).
            "InventorySystem.Items.Firearms.Ammo.AmmoItem" => {
                let saved = raw
                    .pickup
                    .as_ref()
                    .and_then(|p| p.fields.get("SavedAmmo"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                mono_float(0.25f32 as f64 + saved as i32 as f32 as f64 * 0.01f32 as f64)
            }
            // 0.01f + KeycardGfx.ExtraWeight
            "InventorySystem.Items.Keycards.KeycardItem" => {
                let extra = raw
                    .keycard_extra_weight
                    .ok_or_else(|| invalid(raw, "keycard without graphics"))?;
                mono_float(0.01f32 as f64 + extra as f64)
            }
            other => {
                return Err(invalid(
                    raw,
                    &format!("unmodelled weight computation in {other}"),
                ));
            }
        },
        other => return Err(invalid(raw, &format!("unknown weight rule {other}"))),
    };
    Ok(ItemWeight::Known(w))
}

/// `TargetHolidays` of a holiday item (`None` for regular items).
fn holidays(
    raw: &RawItem,
    schema: &SchemaSubset,
) -> Result<Option<Vec<HolidayType>>, ItemDataError> {
    let Some(rule) = schema.holiday_items.get(&raw.script) else {
        return Ok(None);
    };
    let list = match rule.source.as_str() {
        "serialized" => {
            let field = rule.field.as_deref().unwrap_or_default();
            match raw.fields.get(field) {
                Some(Value::Array(values)) => values
                    .iter()
                    .filter_map(Value::as_i64)
                    .map(|v| v as i32)
                    .collect(),
                _ => Vec::new(),
            }
        }
        "code" => rule
            .holidays
            .as_ref()
            .ok_or_else(|| invalid(raw, "holiday list could not be read from code"))?
            .iter()
            .map(|&v| v as i32)
            .collect(),
        other => return Err(invalid(raw, &format!("unknown holiday source {other}"))),
    };
    Ok(Some(list))
}

/// The game's Mono runtime evaluates `float` expressions with `double` intermediates and rounds
/// to `float` only when a value is stored (local, field, return value): `0.25f + 30 * 0.01f` is
/// 0.55f there, not the 0.54999995f that pure f32 arithmetic gives. A single operation on two
/// floats followed by a store gives the same result either way, so only multi-operation
/// expressions need this.
fn mono_float(value: f64) -> f32 {
    value as f32
}

/// `Firearm.Weight` on the prefab template (`BaseWeight` + first attachment of each distinct
/// `AttachmentSlot`, matching `FirearmUtils.TotalWeightKg` after `ValidateAttachmentsCode(0)`).
fn firearm_default_weight(raw: &RawItem) -> Result<f32, ItemDataError> {
    let base = raw
        .fields
        .get("<BaseWeight>k__BackingField")
        .and_then(Value::as_f64)
        .ok_or_else(|| invalid(raw, "missing firearm BaseWeight"))? as f32;
    let mut total = base;
    if let Some(firearm) = &raw.firearm {
        let mut seen_slots = std::collections::HashSet::new();
        for sub in &firearm.subcomponents {
            let Some(slot) = sub.fields.get("_slot").and_then(Value::as_i64) else {
                continue;
            };
            if seen_slots.insert(slot) {
                let w = sub
                    .fields
                    .get("_weight")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32;
                total += w;
            }
        }
    }
    Ok(total)
}

fn invalid(raw: &RawItem, message: &str) -> ItemDataError {
    ItemDataError::Invalid(format!(
        "item {} ({}): {message}",
        raw.item_type, raw.prefab
    ))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, ItemDataError> {
    let name = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|e| ItemDataError::Io(name.clone(), e))?;
    serde_json::from_str(&text).map_err(|e| ItemDataError::Json(name, e))
}

#[derive(Deserialize)]
struct ItemsFile {
    items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawItem {
    item_type: i32,
    script: String,
    prefab: String,
    category: i32,
    tier_flags: i32,
    fields: BTreeMap<String, Value>,
    pickup: Option<RawPickup>,
    keycard_extra_weight: Option<f32>,
    #[serde(default)]
    firearm: Option<RawFirearm>,
}

#[derive(Deserialize)]
struct RawFirearm {
    #[serde(default)]
    subcomponents: Vec<RawSubcomponent>,
}

#[derive(Deserialize)]
struct RawSubcomponent {
    #[serde(default)]
    fields: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct RawPickup {
    script: String,
    prefab: String,
    asset_id: Option<u32>,
    fields: BTreeMap<String, Value>,
}

/// The parts of schema.json this module needs.
#[derive(Deserialize)]
struct SchemaSubset {
    enums: Vec<EnumInfo>,
    item_weights: HashMap<String, WeightRule>,
    holiday_items: HashMap<String, HolidayRule>,
}

#[derive(Deserialize)]
struct EnumInfo {
    name: String,
    values: Vec<EnumValue>,
}

#[derive(Deserialize)]
struct EnumValue {
    name: String,
    value: i64,
}

#[derive(Deserialize)]
struct WeightRule {
    kind: String,
    declared_in: String,
    value: Option<f32>,
    field: Option<String>,
}

#[derive(Deserialize)]
struct HolidayRule {
    source: String,
    field: Option<String>,
    holidays: Option<Vec<i64>>,
}
