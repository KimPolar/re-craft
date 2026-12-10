#![cfg(target_os = "windows")]

use glam::IVec3;
use native_resources::{
    mob_spawns::{NaturalMobSpawnLayer, NaturalMobSpawns},
    packs::ResourceId,
};
use native_session::spawn_potential::SpawnPotential;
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

fn number(value: &Value) -> f64 {
    match value.as_str() {
        Some("NaN") => f64::NAN,
        Some("Infinity") => f64::INFINITY,
        Some("-Infinity") => f64::NEG_INFINITY,
        Some("-0.0") => -0.0,
        Some(value) => panic!("unknown number {value}"),
        None => value.as_f64().unwrap(),
    }
}

fn bits(value: f64) -> String {
    if value.is_nan() {
        "nan".into()
    } else {
        format!("{:016x}", value.to_bits())
    }
}

fn settings(costs: &Value) -> NaturalMobSpawns {
    let attributes = json!({"gameplay/natural_mob_spawns":{
        "spawns_by_category":{}, "spawn_costs":costs
    }});
    let mut result = NaturalMobSpawns::default();
    result.apply(
        NaturalMobSpawnLayer::from_attributes(&attributes, |_| Some(false))
            .unwrap()
            .unwrap(),
    );
    result
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn spawn_potential_and_cached_spawn_cost_match_java() {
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
    let pig = "minecraft:pig";
    let zombie = "minecraft:zombie";
    let old = json!({"minecraft:pig":{"energy_budget":100.0,"charge":2.0}});
    let changed = json!({"minecraft:pig":{"energy_budget":100.0,"charge":5.0},
        "minecraft:zombie":{"energy_budget":3.0,"charge":0.75}});
    let no_cost = json!({});
    let mut cases = vec![
        json!([
            {"op":"add","position":[0,0,0],"charge":-2.0},
            {"op":"energy","position":[0,0,0],"charge":1.0},
            {"op":"energy","position":[0,0,0],"charge":-1.0},
            {"op":"energy","position":[0,0,0],"charge":"-0.0"},
            {"op":"energy","position":[1,2,3],"charge":2.0}
        ]),
        json!([
            {"op":"add","position":[i32::MIN,0,i32::MAX],"charge":1.5},
            {"op":"add","position":[i32::MAX,20,i32::MIN],"charge":-2.5},
            {"op":"energy","position":[i32::MAX,0,i32::MAX],"charge":0.25},
            {"op":"add","position":[4,5,6],"charge":"Infinity"},
            {"op":"energy","position":[5,5,6],"charge":-1.0},
            {"op":"add","position":[7,8,9],"charge":"NaN"},
            {"op":"energy","position":[3,2,1],"charge":1.0}
        ]),
        json!([
            {"op":"check","position":[0,0,0],"type":pig,"costs":old},
            {"op":"spawn","position":[0,0,0],"type":pig,"costs":changed},
            {"op":"energy","position":[1,0,0],"charge":1.0},
            {"op":"spawn","position":[0,2,0],"type":pig,"costs":changed},
            {"op":"energy","position":[0,1,0],"charge":1.0},
            {"op":"check","position":[2,0,0],"type":zombie,"costs":no_cost},
            {"op":"spawn","position":[2,0,0],"type":zombie,"costs":changed},
            {"op":"energy","position":[3,0,0],"charge":1.0},
            {"op":"existing","position":[5,0,0],"type":zombie,"costs":changed},
            {"op":"check","position":[5,0,0],"type":zombie,"costs":changed}
        ]),
    ];
    for seed in 0..64_i32 {
        let mut operations = Vec::new();
        for index in 0..8_i32 {
            let position = [
                seed - index * 3,
                index - 4,
                (seed * 11 + index * 7) % 43 - 21,
            ];
            let charge = f64::from((seed + index * 5) % 13 - 6) / 7.0;
            operations.push(json!({"op":"add","position":position,"charge":charge}));
            operations.push(json!({
                "op":"energy","position":[index - 3, seed - 17, index * 2 - 9],
                "charge":f64::from(index - 4) / 3.0
            }));
        }
        cases.push(Value::Array(operations));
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
    let source = temp.path().join("SpawnPotentialOracle.java");
    std::fs::write(&source, include_str!("java/SpawnPotentialOracle.java")).unwrap();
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
        .arg("SpawnPotentialOracle")
        .arg(input)
        .arg(&output));
    let expected: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(expected.len(), cases.len());
    for (case, expected) in cases.iter().zip(expected) {
        let mut potential = SpawnPotential::default();
        let mut actual = Vec::new();
        for op in case.as_array().unwrap() {
            let position = op["position"].as_array().unwrap();
            let position = IVec3::new(
                position[0].as_i64().unwrap() as i32,
                position[1].as_i64().unwrap() as i32,
                position[2].as_i64().unwrap() as i32,
            );
            match op["op"].as_str().unwrap() {
                "add" => potential.add_charge(position, number(&op["charge"])),
                "energy" => {
                    let energy = potential.energy_change(position, number(&op["charge"]));
                    actual.push(json!(bits(energy)));
                }
                "check" | "spawn" | "existing" => {
                    let entity = ResourceId::parse(op["type"].as_str().unwrap()).unwrap();
                    let settings = settings(&op["costs"]);
                    match op["op"].as_str().unwrap() {
                        "check" => {
                            actual.push(json!(potential.can_spawn(position, &entity, &settings)))
                        }
                        "spawn" => potential.after_spawn(position, &entity, &settings),
                        "existing" => potential.add_existing(position, &entity, &settings),
                        _ => unreachable!(),
                    }
                }
                name => panic!("unexpected operation {name}"),
            }
        }
        assert_eq!(json!(actual), expected, "{case}");
    }
    eprintln!(
        "Compared {} natural-spawn density scenarios with Java",
        cases.len()
    );
}
