use std::{collections::BTreeMap, path::PathBuf, process::Command};

use anyhow::{Result, ensure};
use native_core::random::DecorationRandom;
use native_resources::placed_feature::{LayerBlock, PlacedFeature, PlacementEnvironment};
use serde_json::{Value, json};

#[derive(Clone, Copy, Eq, PartialEq)]
enum Block {
    Air,
    Stone,
    Bedrock,
    Water,
    Lava,
}

struct Environment {
    profile: i32,
    changes: BTreeMap<[i32; 3], Block>,
}
impl Environment {
    fn block(&self, [x, y, z]: [i32; 3]) -> Block {
        if let Some(block) = self.changes.get(&[x, y, z]) {
            return *block;
        }
        if y == 0 {
            return Block::Bedrock;
        }
        if (1..=3).contains(&y) {
            return Block::Stone;
        }
        if self.profile >= 1 && (6..=7).contains(&y) && (x * 3 + z * 7).rem_euclid(5) != 0 {
            return Block::Stone;
        }
        if self.profile >= 2 && y == 9 && (x + z).rem_euclid(3) == 0 {
            return Block::Water;
        }
        if self.profile >= 2 && y == 10 && (x + z).rem_euclid(3) == 1 {
            return Block::Lava;
        }
        Block::Air
    }
}
impl PlacementEnvironment for Environment {
    fn min_y(&self) -> i32 {
        0
    }
    fn heightmap(&mut self, kind: &str, x: i32, z: i32) -> Result<i32> {
        ensure!(kind == "MOTION_BLOCKING", "wrong layer heightmap");
        Ok((0..16)
            .rev()
            .find(|&y| self.block([x, y, z]) != Block::Air)
            .map_or(0, |y| y + 1))
    }
    fn biome_allows(&mut self, _: [i32; 3]) -> Result<bool> {
        Ok(true)
    }
    fn layer_block(&mut self, pos: [i32; 3]) -> Result<LayerBlock> {
        Ok(match self.block(pos) {
            Block::Air | Block::Water | Block::Lava => LayerBlock::Empty,
            Block::Bedrock => LayerBlock::Bedrock,
            Block::Stone => LayerBlock::Other,
        })
    }
}

fn count(kind: i32) -> Value {
    match kind {
        0 => json!(1),
        1 => json!(3),
        2 => json!({"type":"minecraft:uniform","min_inclusive":0,"max_inclusive":3}),
        3 => json!({"type":"minecraft:trapezoid","min":0,"max":4,"plateau":0}),
        _ => unreachable!(),
    }
}
fn feature(kind: i32, pipeline: i32) -> PlacedFeature {
    let mut placement = vec![json!({"type":"minecraft:count_on_every_layer","count":count(kind)})];
    match pipeline {
        0 => {}
        1 => placement.push(json!({"type":"minecraft:in_square"})),
        2 => placement.push(json!({"type":"minecraft:count_on_every_layer","count":1})),
        _ => unreachable!(),
    }
    PlacedFeature::decode(&json!({"feature":"minecraft:test","placement":placement})).unwrap()
}

#[test]
fn layered_placement_rejects_invalid_counts_and_unavailable_blocks() {
    for value in [json!(-1), json!(257)] {
        assert!(
            PlacedFeature::decode(&json!({"feature":"minecraft:test","placement":[
                {"type":"minecraft:count_on_every_layer","count":value}
            ]}))
            .is_err()
        );
    }
    struct Missing;
    impl PlacementEnvironment for Missing {
        fn min_y(&self) -> i32 {
            0
        }
        fn heightmap(&mut self, _: &str, _: i32, _: i32) -> Result<i32> {
            Ok(8)
        }
        fn biome_allows(&mut self, _: [i32; 3]) -> Result<bool> {
            Ok(true)
        }
    }
    let feature = feature(0, 0);
    let mut positions = feature.positions([8, 0, 8], 0, 16).unwrap();
    let mut random = DecorationRandom::new(42);
    assert!(positions.next(&mut random, &mut Missing).is_err());
    assert!(positions.next(&mut random, &mut Missing).is_err());
}

#[test]
fn layered_modifier_collects_candidates_before_features_mutate_world_or_rng() {
    let collect = |mutate: bool| {
        let feature = feature(1, 0);
        let mut env = Environment {
            profile: 0,
            changes: BTreeMap::new(),
        };
        let mut random = DecorationRandom::new(42);
        let mut positions = feature.positions([8, 0, 8], 0, 16).unwrap();
        let mut result = Vec::new();
        while let Some(pos) = positions.next(&mut random, &mut env).unwrap() {
            result.push(pos);
            if mutate {
                random.next_int_bound(101).unwrap();
                env.changes.insert(pos, Block::Stone);
            }
        }
        result
    };
    let expected = collect(false);
    assert_eq!(expected.len(), 3);
    assert_eq!(collect(true), expected);
}

fn run(command: &mut Command) -> String {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "Java layer oracle failed: {}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .rev()
            .take(25)
            .collect::<Vec<_>>()
            .join("\n")
    );
    String::from_utf8(out.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    profile: i32,
    kind: i32,
    pipeline: i32,
    mutate: bool,
    seed: i64,
    next: i64,
    positions: Vec<([i32; 3], i32)>,
}
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn layered_feature_placer_batches_match_java() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java=std::env::var_os("MINECRAFT_JAVA_HOME").or_else(||std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(||PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
        .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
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
    let source = temp.path().join("CountOnEveryLayerOracle.java");
    std::fs::write(&source, include_str!("java/CountOnEveryLayerOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("CountOnEveryLayerOracle"));
    let mut cases: Vec<Case> = Vec::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", profile, kind, pipeline, mutate, seed, next] => cases.push(Case {
                profile: profile.parse().unwrap(),
                kind: kind.parse().unwrap(),
                pipeline: pipeline.parse().unwrap(),
                mutate: *mutate == "1",
                seed: seed.parse().unwrap(),
                next: next.parse().unwrap(),
                positions: Vec::new(),
            }),
            ["P", x, y, z, extra] => cases.last_mut().unwrap().positions.push((
                [x.parse().unwrap(), y.parse().unwrap(), z.parse().unwrap()],
                extra.parse().unwrap(),
            )),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 216);
    for (index, case) in cases.iter().enumerate() {
        let feature = feature(case.kind, case.pipeline);
        let mut env = Environment {
            profile: case.profile,
            changes: BTreeMap::new(),
        };
        let mut random = DecorationRandom::new(case.seed);
        let mut positions = feature.positions([8, 0, 8], 0, 16).unwrap();
        let mut actual = Vec::new();
        while let Some(pos) = positions.next(&mut random, &mut env).unwrap() {
            actual.push((pos, random.next_int_bound(101).unwrap()));
            if case.mutate {
                env.changes.insert(pos, Block::Stone);
            }
        }
        assert_eq!(actual, case.positions, "positions {index}");
        assert_eq!(random.next_long(), case.next, "random {index}");
    }
}
