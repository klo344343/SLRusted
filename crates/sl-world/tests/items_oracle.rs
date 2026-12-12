//! Item templates against the item dump of the official server (`tools/oracle-plugin`,
//! `data/oracle/items.json`). Skipped when the local data is missing.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use sl_world::items::HOLIDAY_NONE;
use sl_world::{ItemDatabase, ItemWeight};

#[derive(Deserialize)]
struct OracleItems {
    items: Vec<OracleItem>,
}

#[derive(Deserialize)]
struct OracleItem {
    item_type: i32,
    name: String,
    script: String,
    prefab: String,
    category: i32,
    tier_flags: i32,
    weight: f32,
    pickup: Option<OraclePickup>,
}

#[derive(Deserialize)]
struct OraclePickup {
    script: String,
    prefab: String,
    asset_id: u32,
}

fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
}

#[test]
fn item_templates_match_official_server() {
    let (items, schema, oracle) = (
        data_dir().join("world/items.json"),
        data_dir().join("schema/schema.json"),
        data_dir().join("oracle/items.json"),
    );
    if !items.exists() || !schema.exists() || !oracle.exists() {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing oracle item fixtures"
        );
        eprintln!(
            "skipped: need data/world/items.json, data/schema/schema.json and data/oracle/items.json"
        );
        return;
    }
    let db = ItemDatabase::load(&items, &schema).expect("item database");
    let oracle: OracleItems =
        serde_json::from_str(&std::fs::read_to_string(&oracle).unwrap()).unwrap();
    let available = db.available(HOLIDAY_NONE);

    let mut problems = Vec::new();
    let ours: Vec<i32> = available.keys().copied().collect();
    let theirs: Vec<i32> = oracle.items.iter().map(|i| i.item_type).collect();
    if ours != theirs {
        problems.push(format!(
            "available item types differ:\n  ours   {ours:?}\n  server {theirs:?}"
        ));
    }

    let (mut weights_checked, mut firearms) = (0, 0);
    for o in &oracle.items {
        let Some(t) = available.get(&o.item_type) else {
            continue;
        };
        let fields = [
            ("name", t.name.clone(), o.name.clone()),
            ("script", t.script.clone(), o.script.clone()),
            ("prefab", t.prefab.clone(), o.prefab.clone()),
            ("category", t.category.to_string(), o.category.to_string()),
            (
                "tier flags",
                t.tier_flags.to_string(),
                o.tier_flags.to_string(),
            ),
        ];
        for (what, ours, theirs) in fields {
            if ours != theirs {
                problems.push(format!("{}: {what} {ours} vs server {theirs}", o.name));
            }
        }
        match (&t.pickup, &o.pickup) {
            (Some(p), Some(op)) => {
                if p.asset_id != Some(op.asset_id) || p.script != op.script || p.prefab != op.prefab
                {
                    problems.push(format!(
                        "{}: pickup {:?}/{} vs server {}/{}",
                        o.name, p.asset_id, p.prefab, op.asset_id, op.prefab
                    ));
                }
            }
            (None, None) => {}
            _ => problems.push(format!("{}: pickup presence differs", o.name)),
        }
        match t.weight {
            ItemWeight::Known(w) => {
                weights_checked += 1;
                if w != o.weight {
                    problems.push(format!("{}: weight {w} vs server {}", o.name, o.weight));
                }
            }
            ItemWeight::Firearm { default_kg } => {
                firearms += 1;
                weights_checked += 1;
                if default_kg != o.weight {
                    problems.push(format!(
                        "{}: firearm default weight {default_kg} vs server {}",
                        o.name, o.weight
                    ));
                }
            }
        }
    }

    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
    eprintln!(
        "{} items match the official server ({weights_checked} weights bit-exact, including {firearms} firearms)",
        oracle.items.len()
    );
}
