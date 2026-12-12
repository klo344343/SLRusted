//! Builds every networked object template from the extracted data (skipped when absent).

use std::path::Path;

use mirror_proto::component::{Component, serialize_server};
use sl_proto::{Schema, Templates};

fn load() -> Option<(Schema, Templates)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let (schema, identities) = (
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
    );
    if !schema.exists() || !identities.exists() {
        eprintln!("skipped: run tools/schema-extract and tools/asset-extract first");
        return None;
    }
    let schema = Schema::load(&schema).unwrap();
    let templates = Templates::load(&schema, &identities).unwrap();
    Some((schema, templates))
}

#[test]
fn every_template_builds_and_serializes() {
    let Some((schema, templates)) = load() else {
        return;
    };
    assert_eq!(templates.scene.len(), 8);
    let player = templates
        .prefabs
        .values()
        .find(|p| p.object == "Player")
        .expect("player prefab");
    // Same native Player asset 3816198336. 15.0.0 removed FastRoundRestartController
    // between InteractionCoordinator and Inventory; all other component slots stay ordered.
    let scripts: Vec<_> = player
        .behaviours
        .iter()
        .map(|b| b.script.as_str())
        .collect();
    let coordinator = scripts
        .iter()
        .position(|&s| s == "Interactables.InteractionCoordinator")
        .unwrap();
    let inventory = scripts
        .iter()
        .position(|&s| s == "InventorySystem.Inventory")
        .unwrap();
    let restart = scripts
        .iter()
        .position(|&s| s == "FastRoundRestartController");
    match schema.game_version.as_deref() {
        Some("15.0.0") => {
            assert_eq!(scripts.len(), 24);
            assert_eq!(restart, None);
            assert_eq!(inventory, coordinator + 1);
        }
        Some("14.2.9") => {
            assert_eq!(scripts.len(), 25);
            assert_eq!(restart, Some(coordinator + 1));
            assert_eq!(inventory, coordinator + 2);
        }
        other => panic!("unvalidated native Player prefab layout: {other:?}"),
    }
    assert!(scripts.contains(&"ReferenceHub"));

    let mut custom = std::collections::BTreeSet::new();
    let mut unset = std::collections::BTreeSet::new();
    for t in templates.scene.iter().chain(templates.prefabs.values()) {
        let mut states: Vec<_> = t.behaviours.iter().map(|b| b.state.clone()).collect();
        let mut refs: Vec<&mut dyn Component> =
            states.iter_mut().map(|s| s as &mut dyn Component).collect();
        let (owner, observers) = serialize_server(&mut refs, true, 0.0);
        if !t.behaviours.is_empty() {
            assert!(!owner.is_empty() && !observers.is_empty(), "{}", t.object);
        }
        custom.extend(
            t.behaviours
                .iter()
                .filter_map(|b| b.custom_serialize.clone()),
        );
        unset.extend(
            t.behaviours
                .iter()
                .flat_map(|b| b.unset.iter().map(move |v| format!("{}.{v}", b.script))),
        );
    }
    eprintln!("custom OnSerialize in use: {custom:?}");
    eprintln!("set by game code before spawning: {unset:?}");
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// One object from the oracle's spawns.json against its template: per component, the initial
/// serialization. Returns the components that differ as (script, ours, theirs).
fn compare(
    t: &sl_proto::ObjectTemplate,
    oracle: &serde_json::Value,
) -> Vec<(String, String, String)> {
    let theirs = oracle["behaviours"].as_array().unwrap();
    assert_eq!(
        t.behaviours.len(),
        theirs.len(),
        "{}: component count",
        t.object
    );
    let mut diffs = Vec::new();
    for (b, o) in t.behaviours.iter().zip(theirs) {
        assert_eq!(
            b.script,
            o["script"].as_str().unwrap(),
            "{}: component order",
            t.object
        );
        let mut w = mirror_proto::NetworkWriter::new();
        mirror_proto::component::serialize_component(&b.state, &mut w, true);
        let (ours, theirs) = (hex(w.as_bytes()), o["initial"].as_str().unwrap().to_owned());
        if ours != theirs {
            diffs.push((b.script.clone(), ours, theirs));
        }
    }
    diffs
}

#[test]
fn templates_match_the_official_server() {
    let Some((_, templates)) = load() else { return };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/oracle-spawns/spawns.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        eprintln!("skipped: no oracle spawns.json");
        return;
    };
    let oracle: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut report = Vec::new();
    for o in oracle["spawned"].as_array().unwrap() {
        let scene_id = u64::from_str_radix(o["scene_id"].as_str().unwrap(), 16).unwrap();
        if scene_id == 0 {
            continue;
        }
        let t = templates
            .scene
            .iter()
            .find(|t| t.scene_id == scene_id)
            .expect("scene object");
        report.extend(compare(t, o).into_iter().map(|d| (t.object.clone(), d)));
    }
    let player = templates
        .prefabs
        .values()
        .find(|p| p.object == "Player")
        .unwrap();
    report.extend(
        compare(player, &oracle["player_prefab"])
            .into_iter()
            .map(|d| ("Player".to_owned(), d)),
    );
    for (object, (script, ours, theirs)) in &report {
        eprintln!("{object} / {script}\n  ours   {ours}\n  theirs {theirs}");
    }
    // Everything else matches byte for byte. These differ because server code changes them right
    // after instantiation; the game layer ports that code (the player's part is in sl-game, whose
    // player_oracle test matches the official server exactly).
    let expected = [
        ("Warhead Controller", "AlphaWarheadController"), // CooldownEndTime reset to 0
        ("Config Synchronizer", "ServerConfigSynchronizer"), // filled from the config
        ("Player", "PlayerEffectsController"),            // one entry per status effect
        ("Player", "ReferenceHub"),                       // player id assigned in Awake
        ("Player", "InventorySystem.Inventory"),          // CurItem = ItemIdentifier.None
    ];
    let differing: Vec<(&str, &str)> = report
        .iter()
        .map(|(o, (s, _, _))| (o.as_str(), s.as_str()))
        .collect();
    assert_eq!(differing, expected);
}
