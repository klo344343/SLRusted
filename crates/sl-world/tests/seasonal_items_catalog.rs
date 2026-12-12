//! Seasonal SCP-adjacent item types outside the oracle runtime sample:
//! present in the catalog, excluded from `available(HOLIDAY_NONE)`, and
//! included on their holidays (`HolidayType` from the schema).
//!
//! Strict on native 15.0 data: the catalog is exactly the 70 templates
//! `ItemType` 0..70, of which 64 are holiday-free (the oracle runtime
//! sample) and the six seasonal templates below are holiday-gated —
//! inactive at `None`, never missing. Under `SLRUSTED_STRICT_FIXTURES=1`
//! missing data fails the test instead of skipping it (same guard as
//! `scp953.rs`/`loadout_commands.rs`), so a skip is never reported as PASS.

use std::path::Path;

use sl_world::ItemDatabase;
use sl_world::items::HOLIDAY_NONE;

/// `MapGeneration.Holidays.HolidayType` values from `data/schema/schema.json`.
const HOLIDAY_CHRISTMAS: i32 = 1;
const HOLIDAY_HALLOWEEN: i32 = 2;

/// `ItemType` values from `data/schema/schema.json`.
const SNOWBALL: i32 = 56;
const COAL: i32 = 57;
const SPECIAL_COAL: i32 = 58;
const SCP1507_TAPE: i32 = 59;
const MARSHMALLOW: i32 = 67;
const SCP021J: i32 = 69;

/// The holiday-gated templates: in the catalog, absent at `HOLIDAY_NONE`.
const SEASONAL: [i32; 6] = [
    SNOWBALL,
    COAL,
    SPECIAL_COAL,
    SCP1507_TAPE,
    MARSHMALLOW,
    SCP021J,
];

#[test]
fn seasonal_items_are_catalogued_but_holiday_gated() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let (items, schema) = (
        root.join("world/items.json"),
        root.join("schema/schema.json"),
    );
    if !items.exists() || !schema.exists() {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing seasonal catalog fixtures"
        );
        eprintln!("skipped: need data/world/items.json and data/schema/schema.json");
        return;
    }
    let db = ItemDatabase::load(&items, &schema).expect("item database");

    // Native 15.0 catalog: exactly ItemType 0..70, no gaps.
    let mut catalogued: Vec<i32> = db.templates.iter().map(|t| t.item_type).collect();
    catalogued.sort_unstable();
    assert_eq!(
        catalogued,
        (0..70).collect::<Vec<i32>>(),
        "15.0 item catalog must be exactly ItemType 0..70"
    );

    let none = db.available(HOLIDAY_NONE);
    let christmas = db.available(HOLIDAY_CHRISTMAS);
    let halloween = db.available(HOLIDAY_HALLOWEEN);

    // 64 active without a holiday; the only inactive templates are the
    // six seasonal ones (present in the catalog, not missing types).
    assert_eq!(
        none.len(),
        64,
        "holiday-free available set must be the 64 oracle types"
    );
    let inactive: Vec<i32> = catalogued
        .iter()
        .copied()
        .filter(|t| !none.contains_key(t))
        .collect();
    assert_eq!(
        inactive,
        SEASONAL.to_vec(),
        "only the seasonal six may be inactive"
    );

    // Serialized `TargetHolidays` (Snowball/Coal/SpecialCoal) and code rules
    // (tape, SCP-021J) gate these at Christmas only; the marshmallow also
    // lists Halloween.
    for item_type in [SNOWBALL, COAL, SPECIAL_COAL, SCP1507_TAPE, SCP021J] {
        assert!(
            christmas.contains_key(&item_type),
            "{item_type} must be available at Christmas"
        );
        assert!(
            !halloween.contains_key(&item_type),
            "{item_type} must not be available at Halloween"
        );
    }
    assert!(christmas.contains_key(&MARSHMALLOW));
    assert!(halloween.contains_key(&MARSHMALLOW));
}
