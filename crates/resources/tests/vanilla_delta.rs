use std::{collections::BTreeMap, path::PathBuf, process::Command};

use anyhow::{Context, Result, bail};
use native_core::random::DecorationRandom;
use native_resources::{
    delta_feature::{DeltaFeature, DeltaWorld},
    ore_feature::OreWorld,
    packs::ResourceId,
};
use serde_json::{Value, json};

fn resolve(value: &Value) -> Result<String> {
    Ok(value
        .as_str()
        .or_else(|| value.get("id").and_then(Value::as_str))
        .context("missing state id")?
        .into())
}

struct World {
    profile: i32,
    mode: i32,
    blocks: BTreeMap<[i32; 3], String>,
    events: Vec<String>,
}

impl World {
    fn new(profile: i32, mode: i32) -> Self {
        Self {
            profile,
            mode,
            blocks: BTreeMap::new(),
            events: Vec::new(),
        }
    }

    fn initial(&self, [x, y, z]: [i32; 3]) -> String {
        let name = if !(0..16).contains(&y) {
            "void_air"
        } else if y < 7 {
            "netherrack"
        } else if y == 7 {
            if self.profile == 1 {
                let choices = [
                    "bedrock",
                    "nether_bricks",
                    "nether_brick_fence",
                    "nether_brick_stairs",
                    "nether_wart",
                    "chest",
                    "spawner",
                    "lava",
                    "air",
                    "netherrack",
                    "netherrack",
                    "netherrack",
                ];
                choices[(x * 13 + z * 7).rem_euclid(choices.len() as i32) as usize]
            } else {
                "netherrack"
            }
        } else if y == 8
            && (self.profile == 2 || (self.profile == 1 && (x * 7 + z * 11).rem_euclid(9) == 0))
        {
            "netherrack"
        } else {
            "air"
        };
        format!("minecraft:{name}")
    }
}

impl OreWorld for World {
    type State = String;

    fn block(&mut self, pos: [i32; 3]) -> Result<String> {
        Ok(self
            .blocks
            .get(&pos)
            .cloned()
            .unwrap_or_else(|| self.initial(pos)))
    }

    fn block_is(&mut self, state: &String, id: &ResourceId) -> Result<bool> {
        Ok(*state == format!("{}:{}", id.namespace, id.path))
    }

    fn is_air(&mut self, state: &String) -> Result<bool> {
        Ok(matches!(
            state.as_str(),
            "minecraft:air" | "minecraft:void_air" | "minecraft:cave_air"
        ))
    }

    fn in_tag(&mut self, _: &String, _: &ResourceId) -> Result<bool> {
        bail!("unexpected tag query")
    }

    fn set_block(&mut self, _: [i32; 3], _: &String, _: i32) -> Result<bool> {
        bail!("unexpected ore write")
    }
}

impl DeltaWorld for World {
    fn write_delta_block(&mut self, [x, y, z]: [i32; 3], state: &String) -> Result<bool> {
        let accepted = (0..16).contains(&y)
            && self.mode != 2
            && (self.mode == 0 || (x.abs() <= 1 && z.abs() <= 1));
        self.events
            .push(format!("W {x} {y} {z} {state} 3 {accepted}"));
        if accepted {
            self.blocks.insert([x, y, z], state.clone());
        }
        Ok(accepted)
    }
}

fn provider(kind: i32, rim: bool) -> Value {
    match kind {
        0 => json!(0),
        1 => json!(if rim { 1 } else { 2 }),
        _ => {
            json!({"type":"minecraft:uniform","min_inclusive":0,"max_inclusive":if rim {2} else {3}})
        }
    }
}

fn feature(size: i32, rim: i32) -> DeltaFeature<String> {
    DeltaFeature::decode(
        &json!({"type":"minecraft:delta_feature","contents":"minecraft:lava",
        "rim":"minecraft:magma_block","size":provider(size, false),"rim_size":provider(rim, true)}),
        &mut resolve,
    )
    .unwrap()
}

#[test]
fn delta_checks_surroundings_and_attempted_writes() {
    let mut world = World::new(0, 2);
    assert!(
        feature(0, 0)
            .place(&mut world, &mut DecorationRandom::new(42), [0, 7, 0])
            .unwrap()
    );
    assert_eq!(world.events, ["W 0 7 0 minecraft:lava 3 false"]);
    assert!(world.blocks.is_empty());
    let mut enclosed = World::new(2, 0);
    assert!(
        !feature(0, 0)
            .place(&mut enclosed, &mut DecorationRandom::new(42), [0, 7, 0])
            .unwrap()
    );
    assert!(enclosed.events.is_empty());
    for invalid in [-1, 17] {
        assert!(
            DeltaFeature::decode(
                &json!({"type":"minecraft:delta_feature", "contents":"minecraft:lava",
            "rim":"minecraft:magma_block", "size":invalid, "rim_size":0}),
                &mut resolve
            )
            .is_err()
        );
    }
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java delta oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    profile: i32,
    size: i32,
    rim: i32,
    y: i32,
    mode: i32,
    seed: i64,
    placed: bool,
    next: i64,
    events: Vec<String>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn delta_pools_match_java() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let version = game.join("versions/26.3");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
    let temp = tempfile::tempdir().unwrap();
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for lib in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let cp = std::env::join_paths(paths).unwrap();
    let source = temp.path().join("DeltaOracle.java");
    std::fs::write(&source, include_str!("java/DeltaOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("DeltaOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", profile, size, rim, y, mode, seed, placed, next] => cases.push(Case {
                profile: profile.parse().unwrap(),
                size: size.parse().unwrap(),
                rim: rim.parse().unwrap(),
                y: y.parse().unwrap(),
                mode: mode.parse().unwrap(),
                seed: seed.parse().unwrap(),
                placed: placed.parse().unwrap(),
                next: next.parse().unwrap(),
                events: Vec::new(),
            }),
            ["W", ..] => cases.last_mut().unwrap().events.push(line.into()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 2592);
    assert!(
        cases
            .iter()
            .any(|case| case.mode == 2 && case.placed && !case.events.is_empty())
    );
    assert!(
        cases
            .iter()
            .flat_map(|case| &case.events)
            .any(|event| event.contains("minecraft:magma_block"))
    );
    assert!((0..16).any(|seed| DecorationRandom::new(seed).next_double() >= 0.9));
    for (index, case) in cases.iter().enumerate() {
        let mut world = World::new(case.profile, case.mode);
        let mut random = DecorationRandom::new(case.seed);
        let result = feature(case.size, case.rim)
            .place(&mut world, &mut random, [0, case.y, 0])
            .unwrap();
        assert_eq!(result, case.placed, "case {index}");
        assert_eq!(world.events, case.events, "case {index}");
        assert_eq!(random.next_long(), case.next, "case {index}");
    }
}
