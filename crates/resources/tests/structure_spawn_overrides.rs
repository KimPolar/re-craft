#![cfg(target_os = "windows")]

use std::{path::PathBuf, process::Command, sync::Arc};

use anyhow::Result;
use native_core::random::LegacyRandom;
use native_resources::{
    datapack_snapshot::DataPackSnapshot,
    datapacks::DataPackSettings,
    entity_category::EntityCategory,
    packs::{ResourceId, ResourceProvider, ResourceStack},
    structure_spawn_overrides::{StructureSpawnBounds, StructureSpawnOverrides},
};
use serde_json::{Value, json};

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
fn vanilla_and_data_pack_structure_overrides_match_java() -> Result<()> {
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
    let mut base = ResourceStack::open(&game)?;
    let entities = base.vanilla_entity_category_registry()?;
    let vanilla = StructureSpawnOverrides::load(&mut base, &entities)?;
    let mut cases = Vec::new();
    for id in base.list_data("worldgen/structure")? {
        let path = format!("data/{}/worldgen/structure/{}.json", id.namespace, id.path);
        let definition: Value = serde_json::from_slice(&base.read_data(&path)?.unwrap())?;
        for seed in [0_i64, 42, -1, i64::MIN, i64::MAX] {
            cases.push((
                0_usize,
                id.clone(),
                json!({"seed":seed,"overrides":definition["spawn_overrides"]}),
            ));
        }
    }
    let custom_id = ResourceId::parse("example:castle")?;
    let hut_id = ResourceId::parse("minecraft:swamp_hut")?;
    let original: Value = serde_json::from_slice(
        &base
            .read_data("data/minecraft/worldgen/structure/swamp_hut.json")?
            .unwrap(),
    )?;
    let mut custom = original.clone();
    custom["spawn_overrides"] = json!({
        "monster":{"bounding_box":"full","spawns":[
            {"type":"minecraft:zombie","weight":0,"count":2},
            {"type":"minecraft:skeleton","weight":5,"count":{"type":"minecraft:uniform","min_inclusive":1,"max_inclusive":4}},
            {"type":"minecraft:item","weight":2,"count":3}
        ]},
        "creature":{"bounding_box":"piece","spawns":[]}
    });
    let mut replacement = original;
    replacement["spawn_overrides"] = json!({
        "water_ambient":{"bounding_box":"piece","spawns":[
            {"type":"minecraft:cod","weight":4,"count":2}
        ]}
    });
    let world = tempfile::tempdir()?;
    let pack = world.path().join("datapacks/overrides");
    let custom_path = pack.join("data/example/worldgen/structure/castle.json");
    let replacement_path = pack.join("data/minecraft/worldgen/structure/swamp_hut.json");
    std::fs::create_dir_all(custom_path.parent().unwrap())?;
    std::fs::create_dir_all(replacement_path.parent().unwrap())?;
    std::fs::write(
        pack.join("pack.mcmeta"),
        br#"{"pack":{"description":"spawn override test","min_format":121,"max_format":121}}"#,
    )?;
    std::fs::write(&custom_path, serde_json::to_vec(&custom)?)?;
    std::fs::write(&replacement_path, serde_json::to_vec(&replacement)?)?;
    let snapshot = Arc::new(DataPackSnapshot::capture(world.path())?);
    // Changing the source after capture must not change the active world's rules.
    std::fs::write(&custom_path, b"{}")?;
    std::fs::write(&replacement_path, b"{}")?;
    let warnings = base.configure_snapshot_data(
        Arc::clone(&snapshot),
        &DataPackSettings {
            enabled: vec!["vanilla".into(), "file/overrides".into()],
            disabled: vec![],
            enabled_features: vec!["minecraft:vanilla".into()],
        },
    )?;
    assert!(warnings.is_empty(), "{warnings:?}");
    snapshot.verify()?;
    let layered = StructureSpawnOverrides::load(&mut base, &entities)?;
    for (id, definition) in [(custom_id, custom), (hut_id, replacement)] {
        for seed in [0_i64, 42, -1, i64::MIN, i64::MAX] {
            cases.push((
                1,
                id.clone(),
                json!({"seed":seed,"overrides":definition["spawn_overrides"]}),
            ));
        }
    }
    let temp = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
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
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("StructureSpawnOverridesOracle.java");
    std::fs::write(
        &source,
        include_str!("java/StructureSpawnOverridesOracle.java"),
    )?;
    run(Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source));
    let input = temp.path().join("cases.json");
    let output = temp.path().join("results.json");
    std::fs::write(
        &input,
        serde_json::to_vec(&cases.iter().map(|(_, _, case)| case).collect::<Vec<_>>())?,
    )?;
    run(Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("StructureSpawnOverridesOracle")
        .arg(input)
        .arg(&output));
    let expected: Vec<Value> = serde_json::from_slice(&std::fs::read(output)?)?;
    assert_eq!(expected.len(), cases.len());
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
    for ((source, id, case), expected) in cases.iter().zip(expected) {
        let registry = if *source == 0 { &vanilla } else { &layered };
        let mut actual = serde_json::Map::new();
        for category in categories {
            let Some(override_) = registry.get(id, category)? else {
                continue;
            };
            let mut random = LegacyRandom::new(case["seed"].as_i64().unwrap());
            let samples: Vec<_> = (0..12)
                .map(|_| match override_.spawns().choose(&mut random) {
                    Some((entity, count)) => {
                        json!([format!("{}:{}", entity.namespace, entity.path), count])
                    }
                    None => Value::Null,
                })
                .collect();
            let bounds = match override_.bounds() {
                StructureSpawnBounds::Piece => "piece",
                StructureSpawnBounds::Full => "full",
            };
            actual.insert(
                category.as_str().into(),
                json!({"bounds":bounds,"samples":samples,"next":random.next_int()}),
            );
        }
        assert_eq!(Value::Object(actual), expected, "{id:?}: {case}");
    }
    eprintln!(
        "Compared {} structure and data-pack cases against Java 26.3",
        cases.len()
    );
    Ok(())
}
