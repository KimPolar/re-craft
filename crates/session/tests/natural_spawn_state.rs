#![cfg(target_os = "windows")]

use glam::IVec3;
use native_resources::{
    entity_category::EntityCategory,
    mob_spawns::{NaturalMobSpawnLayer, NaturalMobSpawns},
    packs::{ResourceId, ResourceStack},
};
use native_session::natural_spawn::{
    ExistingSpawnEntity, ExistingSpawnEntityKind, NaturalSpawnState,
};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command};

fn run(command: &mut Command) {
    let result = command.output().expect("cannot run Java 25");
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

fn settings(costs: &Value) -> NaturalMobSpawns {
    let attributes = json!({"gameplay/natural_mob_spawns":{
        "spawns_by_category":{},"spawn_costs":costs
    }});
    let mut result = NaturalMobSpawns::default();
    result.apply(
        NaturalMobSpawnLayer::from_attributes(&attributes, |_| Some(false))
            .unwrap()
            .unwrap(),
    );
    result
}

fn position(value: &Value) -> IVec3 {
    let values = value["position"].as_array().unwrap();
    IVec3::new(
        values[0].as_i64().unwrap() as i32,
        values[1].as_i64().unwrap() as i32,
        values[2].as_i64().unwrap() as i32,
    )
}

fn category(value: &str) -> EntityCategory {
    [
        EntityCategory::Monster,
        EntityCategory::Creature,
        EntityCategory::Ambient,
        EntityCategory::Axolotls,
        EntityCategory::UndergroundWaterCreature,
        EntityCategory::WaterCreature,
        EntityCategory::WaterAmbient,
        EntityCategory::Misc,
    ]
    .into_iter()
    .find(|category| category.as_str() == value)
    .unwrap()
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn existing_entities_caps_and_spawn_updates_match_java() {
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
    let registry = resources.vanilla_entity_category_registry().unwrap();
    let entity =
        |name: &str, x: i32, mob: bool, persistent: bool, custom: bool, full: bool, near: bool| {
            json!({"type":name,"position":[x,64,1],"mob":mob,"persistent":persistent,
            "custom":custom,"full":full,"near":near})
        };
    let initial = vec![
        entity("minecraft:pig", 1, true, false, false, true, true),
        entity("minecraft:pig", 2, true, true, false, true, true),
        entity("minecraft:zombie", 3, false, false, false, true, true),
        entity("minecraft:zombie", 17, true, false, true, true, false),
        entity("minecraft:cow", 33, true, false, false, false, true),
        entity("minecraft:item", 49, false, false, false, true, true),
        entity("minecraft:zombie", 65, true, false, false, true, false),
    ];
    let costs = json!({
        "minecraft:pig":{"energy_budget":10.0,"charge":0.5},
        "minecraft:zombie":{"energy_budget":3.0,"charge":1.0}
    });
    let mut capped = Vec::new();
    for _ in 0..68 {
        capped.push(entity(
            "minecraft:zombie",
            1,
            true,
            false,
            false,
            true,
            true,
        ));
    }
    capped.push(entity(
        "minecraft:zombie",
        2,
        false,
        false,
        false,
        true,
        true,
    ));
    let mut cases = vec![
        json!({"spawnable_chunks":289,"costs":costs,"entities":initial,"operations":[
            {"op":"counts"},
            {"op":"select","enemies":true,"persistent":true},
            {"op":"select","enemies":false,"persistent":false},
            {"op":"local","category":"creature","position":[1,64,1],"near":true},
            {"op":"local","category":"monster","position":[65,64,1],"near":false},
            {"op":"check","type":"minecraft:pig","position":[8,64,1]},
            {"op":"spawn","type":"minecraft:pig","position":[8,64,1],"near":true},
            {"op":"counts"},
            {"op":"local","category":"creature","position":[1,64,1],"near":true},
            {"op":"check","type":"minecraft:zombie","position":[8,64,1]}
        ]}),
        json!({"spawnable_chunks":289,"costs":{},"entities":capped,"operations":[
            {"op":"counts"},
            {"op":"select","enemies":true,"persistent":true},
            {"op":"local","category":"monster","position":[1,64,1],"near":true},
            {"op":"spawn","type":"minecraft:zombie","position":[4,64,1],"near":true},
            {"op":"select","enemies":true,"persistent":true},
            {"op":"local","category":"monster","position":[1,64,1],"near":true},
            {"op":"spawn","type":"minecraft:zombie","position":[5,64,1],"near":true},
            {"op":"counts"},
            {"op":"local","category":"monster","position":[1,64,1],"near":true}
        ]}),
        json!({"spawnable_chunks":1,"costs":{},"entities":[],"operations":[
            {"op":"counts"},
            {"op":"select","enemies":true,"persistent":true},
            {"op":"local","category":"monster","position":[1,64,1],"near":true},
            {"op":"local","category":"monster","position":[33,64,1],"near":false}
        ]}),
    ];
    for name in [
        "minecraft:zombie",
        "minecraft:pig",
        "minecraft:bat",
        "minecraft:axolotl",
        "minecraft:glow_squid",
        "minecraft:squid",
        "minecraft:cod",
        "minecraft:item",
    ] {
        let id = ResourceId::parse(name).unwrap();
        let category = registry.category(&id).unwrap();
        for mob in [false, true] {
            for flags in 0..4 {
                for full in [false, true] {
                    for near in [false, true] {
                        let observed =
                            entity(name, 1, mob, flags & 1 != 0, flags & 2 != 0, full, near);
                        cases.push(json!({
                            "spawnable_chunks": if full { 289 } else { 1 },
                            "costs":{},"entities":[observed],"operations":[
                                {"op":"counts"},
                                {"op":"select","enemies":true,"persistent":true},
                                {"op":"select","enemies":false,"persistent":false},
                                {"op":"local","category":category.as_str(),"position":[1,64,1],"near":near},
                                {"op":"spawn","type":name,"position":[2,64,1],"near":near},
                                {"op":"counts"},
                                {"op":"local","category":category.as_str(),"position":[1,64,1],"near":near}
                            ]
                        }));
                    }
                }
            }
        }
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
    let source = temp.path().join("NaturalSpawnStateOracle.java");
    std::fs::write(&source, include_str!("java/NaturalSpawnStateOracle.java")).unwrap();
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
        .arg("NaturalSpawnStateOracle")
        .arg(input)
        .arg(&output));
    let expected: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(expected.len(), cases.len());
    let all_categories = [
        EntityCategory::Monster,
        EntityCategory::Creature,
        EntityCategory::Ambient,
        EntityCategory::Axolotls,
        EntityCategory::UndergroundWaterCreature,
        EntityCategory::WaterCreature,
        EntityCategory::WaterAmbient,
        EntityCategory::Misc,
    ];
    for (case, expected) in cases.iter().zip(expected) {
        let mut state = NaturalSpawnState::new(case["spawnable_chunks"].as_i64().unwrap() as i32);
        let mut active_settings = settings(&case["costs"]);
        for entry in case["entities"].as_array().unwrap() {
            let id = ResourceId::parse(entry["type"].as_str().unwrap()).unwrap();
            let category = registry.category(&id).unwrap();
            let kind = if entry["mob"].as_bool().unwrap() {
                ExistingSpawnEntityKind::Mob {
                    persistence_required: entry["persistent"].as_bool().unwrap(),
                    custom_persistence: entry["custom"].as_bool().unwrap(),
                }
            } else {
                ExistingSpawnEntityKind::NonMob
            };
            state
                .add_existing(ExistingSpawnEntity {
                    position: position(entry),
                    entity: &id,
                    category,
                    kind,
                    full_chunk_available: entry["full"].as_bool().unwrap(),
                    player_near_chunk: entry["near"].as_bool().unwrap(),
                    settings: Some(&active_settings),
                })
                .unwrap();
        }
        let mut actual = Vec::new();
        for op in case["operations"].as_array().unwrap() {
            if let Some(costs) = op.get("costs") {
                active_settings = settings(costs);
            }
            match op["op"].as_str().unwrap() {
                "counts" => {
                    let mut counts = serde_json::Map::new();
                    for category in all_categories {
                        counts.insert(category.as_str().into(), json!(state.count(category)));
                    }
                    actual.push(Value::Object(counts));
                }
                "select" => {
                    let selected = state.select_categories(
                        op["enemies"].as_bool().unwrap(),
                        op["persistent"].as_bool().unwrap(),
                    );
                    actual.push(json!(
                        selected
                            .iter()
                            .map(EntityCategory::as_str)
                            .collect::<Vec<_>>()
                    ));
                }
                "local" => actual.push(json!(state.local_allows(
                    category(op["category"].as_str().unwrap()),
                    op["near"].as_bool().unwrap()
                ))),
                "check" => {
                    let id = ResourceId::parse(op["type"].as_str().unwrap()).unwrap();
                    actual.push(json!(state.can_spawn(position(op), &id, &active_settings)));
                }
                "spawn" => {
                    let id = ResourceId::parse(op["type"].as_str().unwrap()).unwrap();
                    state.after_spawn(
                        position(op),
                        &id,
                        registry.category(&id).unwrap(),
                        op["near"].as_bool().unwrap(),
                        &active_settings,
                    );
                }
                other => panic!("unknown operation {other}"),
            }
        }
        assert_eq!(json!(actual), expected, "{case}");
    }
    eprintln!(
        "Compared {} natural-spawn state scenarios with Java",
        cases.len()
    );
}
