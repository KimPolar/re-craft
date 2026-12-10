use std::{collections::BTreeMap, path::PathBuf, process::Command};

use anyhow::{Context, Result, bail};
use native_core::random::DecorationRandom;
use native_resources::{
    ore_feature::OreWorld,
    packs::ResourceId,
    replace_blobs_feature::{ReplaceBlobs, ReplaceBlobsWorld},
};
use serde_json::{Value, json};

#[derive(Clone, Debug, Eq, PartialEq)]
struct State {
    name: String,
    axis: Option<&'static str>,
}

fn state(name: &str) -> State {
    State {
        name: name.into(),
        axis: matches!(name, "minecraft:basalt" | "minecraft:oak_log").then_some("y"),
    }
}

fn resolve(value: &Value) -> Result<State> {
    let name = value
        .as_str()
        .or_else(|| value.get("id").and_then(Value::as_str))
        .context("missing state id")?;
    Ok(state(name))
}

struct World {
    kind: i32,
    profile: i32,
    write_mode: i32,
    blocks: BTreeMap<[i32; 3], State>,
    events: Vec<String>,
}

impl World {
    fn new(kind: i32, profile: i32, write_mode: i32) -> Self {
        Self {
            kind,
            profile,
            write_mode,
            blocks: BTreeMap::new(),
            events: Vec::new(),
        }
    }

    fn initial(&self, [x, y, z]: [i32; 3]) -> State {
        if !(0..16).contains(&y) {
            return state("minecraft:void_air");
        }
        let target = match self.profile {
            0 => (2..=12).contains(&y),
            1 => y >= 2 && (x * 13 + y * 7 + z * 3).rem_euclid(5) != 0,
            _ => y == 1,
        };
        if !target {
            return state("minecraft:stone");
        }
        if self.kind == 0 {
            state("minecraft:netherrack")
        } else {
            State {
                name: "minecraft:oak_log".into(),
                axis: Some(if x & 1 == 0 { "x" } else { "z" }),
            }
        }
    }
}

impl OreWorld for World {
    type State = State;

    fn block(&mut self, pos: [i32; 3]) -> Result<State> {
        Ok(self
            .blocks
            .get(&pos)
            .cloned()
            .unwrap_or_else(|| self.initial(pos)))
    }

    fn block_is(&mut self, block: &State, id: &ResourceId) -> Result<bool> {
        Ok(block.name == format!("{}:{}", id.namespace, id.path))
    }

    fn in_tag(&mut self, _: &State, _: &ResourceId) -> Result<bool> {
        bail!("unexpected tag query")
    }

    fn is_air(&mut self, _: &State) -> Result<bool> {
        bail!("unexpected air query")
    }

    fn set_block(&mut self, _: [i32; 3], _: &State, _: i32) -> Result<bool> {
        bail!("unexpected ore write")
    }
}

impl ReplaceBlobsWorld for World {
    fn build_bounds(&mut self) -> Result<(i32, i32)> {
        Ok((0, 15))
    }

    fn write_blob_block(&mut self, [x, y, z]: [i32; 3], block: &State) -> Result<bool> {
        let accepted = (0..16).contains(&y)
            && self.write_mode != 2
            && (self.write_mode == 0 || ((x - 8).abs() <= 1 && (z - 8).abs() <= 1));
        self.events
            .push(format!("W {x} {y} {z} {} 3 {accepted}", block.name));
        if accepted {
            self.blocks.insert([x, y, z], block.clone());
        }
        Ok(accepted)
    }
}

fn feature(kind: i32, radius: Value) -> ReplaceBlobs<State> {
    ReplaceBlobs::decode(
        &json!({"type":"minecraft:netherrack_replace_blobs",
            "target":if kind == 0 {"minecraft:netherrack"} else {"minecraft:oak_log"},
            "state":"minecraft:basalt", "radius":radius}),
        &mut resolve,
    )
    .unwrap()
}

#[test]
fn blobs_use_block_identity_order_and_attempted_write_result() {
    let mut world = World::new(1, 0, 2);
    let mut random = DecorationRandom::new(42);
    assert!(
        feature(1, json!(1))
            .place(&mut world, &mut random, [8, 8, 8])
            .unwrap()
    );
    assert!(world.blocks.is_empty());
    assert_eq!(
        world.events,
        [
            "W 8 8 8 minecraft:basalt 3 false",
            "W 7 8 8 minecraft:basalt 3 false",
            "W 8 7 8 minecraft:basalt 3 false",
            "W 8 8 9 minecraft:basalt 3 false",
            "W 8 8 7 minecraft:basalt 3 false",
            "W 8 9 8 minecraft:basalt 3 false",
            "W 9 8 8 minecraft:basalt 3 false",
        ]
    );

    let mut empty = World::new(0, 2, 0);
    let mut random = DecorationRandom::new(42);
    assert!(
        !feature(0, json!(3))
            .place(&mut empty, &mut random, [8, 30, 8])
            .unwrap()
    );
    assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
    for radius in [-1, 13] {
        assert!(
            ReplaceBlobs::decode(
                &json!({"type":"minecraft:netherrack_replace_blobs",
            "target":"minecraft:netherrack","state":"minecraft:basalt","radius":radius}),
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
        "Java blob oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    kind: i32,
    profile: i32,
    radius: i32,
    y: i32,
    write_mode: i32,
    seed: i64,
    placed: bool,
    next: i64,
    events: Vec<String>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn replacement_blobs_match_java() {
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
    let source = temp.path().join("ReplaceBlobsOracle.java");
    std::fs::write(&source, include_str!("java/ReplaceBlobsOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("ReplaceBlobsOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            [
                "C",
                kind,
                profile,
                radius,
                y,
                write_mode,
                seed,
                placed,
                next,
            ] => cases.push(Case {
                kind: kind.parse().unwrap(),
                profile: profile.parse().unwrap(),
                radius: radius.parse().unwrap(),
                y: y.parse().unwrap(),
                write_mode: write_mode.parse().unwrap(),
                seed: seed.parse().unwrap(),
                placed: placed.parse().unwrap(),
                next: next.parse().unwrap(),
                events: Vec::new(),
            }),
            ["W", ..] => cases.last_mut().unwrap().events.push(line.into()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 1296);
    assert!(
        cases
            .iter()
            .any(|case| case.write_mode == 2 && case.placed && !case.events.is_empty())
    );
    for (index, case) in cases.iter().enumerate() {
        let radius = match case.radius {
            0 => json!(0),
            1 => json!(2),
            2 => json!({"type":"minecraft:uniform","min_inclusive":0,"max_inclusive":3}),
            _ => json!({"type":"minecraft:uniform","min_inclusive":3,"max_inclusive":7}),
        };
        let mut world = World::new(case.kind, case.profile, case.write_mode);
        let mut random = DecorationRandom::new(case.seed);
        let result = feature(case.kind, radius)
            .place(&mut world, &mut random, [8, case.y, 8])
            .unwrap();
        assert_eq!(result, case.placed, "case {index}");
        assert_eq!(world.events, case.events, "case {index}");
        assert_eq!(random.next_long(), case.next, "case {index}");
    }
}
