#![cfg(target_os = "windows")]

use native_core::random::LegacyRandom;
use native_resources::{
    entity_category::EntityCategory,
    mob_spawns::resolve_natural_mob_spawns,
    natural_spawn_environment::NaturalSpawnEnvironmentRegistry,
    packs::{ResourceId, ResourceProvider, ResourceStack},
};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command, sync::Arc, time::Instant};

fn run(command: &mut Command) {
    let output = command.output().expect("cannot run Java 25");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn every_spawn_category_and_cost_matches_java_layers() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let mut resources = ResourceStack::open(&game).unwrap();
    let started = Instant::now();
    let registry = Arc::new(resources.vanilla_entity_category_registry().unwrap());
    let environment = NaturalSpawnEnvironmentRegistry::from_definition(
        &mut resources,
        &json!({}),
        Arc::clone(&registry),
    )
    .unwrap();
    eprintln!("Prepared natural spawn registry in {:?}", started.elapsed());
    let attribute = |value| json!({"minecraft:gameplay/natural_mob_spawns":value});
    let base = attribute(json!({
        "spawns_by_category": {
            "monster": [
                {"type":"minecraft:zombie","weight":3,"count":2},
                {"type":"minecraft:skeleton","weight":5,"count":{"type":"minecraft:uniform","min_inclusive":1,"max_inclusive":4}}
            ],
            "creature": [{"type":"minecraft:pig","weight":1,"count":4}],
            "ambient": [{"type":"minecraft:bat","weight":10,"count":8}],
            "axolotls": [{"type":"minecraft:axolotl","weight":1,"count":1}],
            "underground_water_creature": [{"type":"minecraft:glow_squid","weight":3,"count":2}],
            "water_creature": [{"type":"minecraft:squid","weight":7,"count":2}],
            "water_ambient": [{"type":"minecraft:cod","weight":2,"count":3}],
            "misc": [{"type":"minecraft:item","weight":1,"count":1}]
        },
        "spawn_costs": {
            "minecraft:zombie":{"energy_budget":1.5,"charge":0.25},
            "minecraft:pig":{"energy_budget":-0.0,"charge":-0.75},
            "minecraft:item":{"energy_budget":2.0,"charge":0.0}
        }
    }));
    let overlay = attribute(json!({"modifier":"overlay","argument":{
        "spawns_by_category":{"monster":[],"water_creature":[
            {"type":"minecraft:dolphin","weight":4,"count":2}
        ]},
        "spawn_costs":{
            "minecraft:pig":{"energy_budget":3.0,"charge":0.75},
            "minecraft:skeleton":{"energy_budget":4.5,"charge":1.25}
        }
    }}));
    let empty = attribute(json!({"spawns_by_category":{},"spawn_costs":{}}));
    let no_categories = attribute(json!({"modifier":"overlay","argument":{
        "spawns_by_category":{},"spawn_costs":{}
    }}));
    let stacks = [
        vec![],
        vec![base.clone()],
        vec![base.clone(), no_categories],
        vec![base.clone(), overlay.clone()],
        vec![base.clone(), overlay.clone(), empty.clone()],
        vec![base.clone(), empty, overlay],
    ];
    let cost_entities = json!([
        "minecraft:zombie",
        "minecraft:skeleton",
        "minecraft:pig",
        "minecraft:item",
        "minecraft:sheep",
        "minecraft:cod"
    ]);
    let mut cases = Vec::new();
    for layers in stacks {
        for seed in [0_i64, 42, -1, i64::MIN, i64::MAX] {
            cases.push(json!({"layers":layers,"seed":seed,"cost_entities":cost_entities}));
        }
    }
    for biome in resources.list_data("worldgen/biome").unwrap() {
        let path = format!(
            "data/{}/worldgen/biome/{}.json",
            biome.namespace, biome.path
        );
        let data: Value =
            serde_json::from_slice(&resources.read_data(&path).unwrap().unwrap()).unwrap();
        let mut layer = serde_json::Map::new();
        if let Some(value) = data
            .get("attributes")
            .and_then(|v| v.get("minecraft:gameplay/natural_mob_spawns"))
        {
            layer.insert(
                "minecraft:gameplay/natural_mob_spawns".into(),
                value.clone(),
            );
        }
        cases.push(json!({
            "layers":[layer],"seed":42,"cost_entities":cost_entities,"biome":path,
            "biome_id":format!("{}:{}", biome.namespace, biome.path)
        }));
    }
    let temp = tempfile::tempdir().unwrap();
    let version = game.join("versions/26.3");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths).unwrap();
    let source = temp.path().join("NaturalMobSpawnSettingsOracle.java");
    std::fs::write(
        &source,
        include_str!("java/NaturalMobSpawnSettingsOracle.java"),
    )
    .unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source));
    let input = temp.path().join("input.json");
    let output = temp.path().join("output.json");
    std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
    run(Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("NaturalMobSpawnSettingsOracle")
        .arg(input)
        .arg(&output));
    let results: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(results.len(), cases.len());
    eprintln!(
        "Compared {} spawn settings across eight categories with Java",
        cases.len()
    );
    let categories = [
        EntityCategory::Monster,
        EntityCategory::Creature,
        EntityCategory::Ambient,
        EntityCategory::Axolotls,
        EntityCategory::UndergroundWaterCreature,
        EntityCategory::WaterCreature,
        EntityCategory::WaterAmbient,
        EntityCategory::Misc,
    ];
    for (case, expected) in cases.iter().zip(results) {
        let layers = case["layers"].as_array().unwrap();
        let empty = json!({});
        let dimension = layers.first().unwrap_or(&empty);
        let biome = layers.get(1).unwrap_or(&empty);
        let later = layers.get(2..).unwrap_or(&[]);
        let settings = if let Some(biome_id) = case.get("biome_id").and_then(Value::as_str) {
            environment.for_biome_at(biome_id, |_| None)
        } else {
            resolve_natural_mob_spawns(dimension, biome, later, |id| registry.is_misc(id))
        }
        .unwrap_or_else(|error| panic!("{case}: {error:#}"));
        let mut actual_categories = serde_json::Map::new();
        for category in categories {
            let list = settings.category(category);
            let mut random = LegacyRandom::new(case["seed"].as_i64().unwrap());
            let samples: Vec<_> = (0..12)
                .map(|_| match list.and_then(|list| list.choose(&mut random)) {
                    Some((id, count)) => json!([format!("{}:{}", id.namespace, id.path), count]),
                    None => Value::Null,
                })
                .collect();
            actual_categories.insert(
                category.as_str().into(),
                json!({"defined":list.is_some(),"samples":samples,"next":random.next_int()}),
            );
        }
        let mut actual_costs = serde_json::Map::new();
        for entity in case["cost_entities"].as_array().unwrap() {
            let name = entity.as_str().unwrap();
            let cost = settings.cost(&ResourceId::parse(name).unwrap());
            actual_costs.insert(
                name.into(),
                match cost {
                    Some(cost) => json!([
                        cost.energy_budget.to_bits() as i64,
                        cost.charge.to_bits() as i64
                    ]),
                    None => Value::Null,
                },
            );
        }
        assert_eq!(
            json!({"categories":actual_categories,"costs":actual_costs}),
            expected,
            "case {case}"
        );
    }
}
