use std::{path::PathBuf, process::Command};

use anyhow::{Result, bail};
use native_core::random::DecorationRandom;
use native_resources::placed_feature::{PlacedFeature, PlacementEnvironment};
use serde_json::{Value, json};

const ORIGINS: [[i32; 3]; 10] = [
    [-17, 0, -1],
    [-16, 0, -16],
    [-1, 0, -1],
    [0, 0, 0],
    [15, 0, 15],
    [16, 0, 16],
    [100, 0, 0],
    [-20, 0, 60],
    [i32::MIN, 0, i32::MAX],
    [i32::MAX, 0, i32::MIN],
];

fn fixed() -> Value {
    json!({"type":"minecraft:fixed_placement","positions":[
        [-17,49,-1],[-16,5,-16],[-1,9,-1],[0,10,0],[15,20,15],[16,11,16],
        [100,49,0],[100,49,0],[101,50,1],
        [i32::MIN,5,i32::MAX],[i32::MAX,6,i32::MIN]
    ]})
}

fn feature(pipeline: i32) -> PlacedFeature {
    let mut modifiers = Vec::new();
    if pipeline == 2 {
        modifiers.push(json!({"type":"minecraft:count","count":2}));
    }
    if pipeline == 3 {
        modifiers.push(json!({"type":"minecraft:in_square"}));
    }
    modifiers.push(fixed());
    if pipeline == 1 || pipeline == 4 {
        if pipeline == 4 {
            modifiers.push(json!({"type":"minecraft:count","count":2}));
        }
        modifiers.push(json!({"type":"minecraft:in_square"}));
    }
    if pipeline == 5 {
        modifiers.push(fixed());
    }
    PlacedFeature::decode(&json!({"feature":"minecraft:test","placement":modifiers})).unwrap()
}

struct Environment;
impl PlacementEnvironment for Environment {
    fn min_y(&self) -> i32 {
        0
    }
    fn heightmap(&mut self, _: &str, _: i32, _: i32) -> Result<i32> {
        bail!("unexpected heightmap lookup")
    }
    fn biome_allows(&mut self, _: [i32; 3]) -> Result<bool> {
        bail!("unexpected biome lookup")
    }
}

#[test]
fn fixed_placement_rejects_invalid_positions() {
    for positions in [
        Value::Null,
        json!([[0, 1]]),
        json!([[0, 1, 2, 3]]),
        json!([[0, 1.5, 2]]),
        json!([[0, 2147483648_i64, 2]]),
    ] {
        let value = json!({"feature":"minecraft:test","placement":[
            {"type":"minecraft:fixed_placement","positions":positions}
        ]});
        assert!(PlacedFeature::decode(&value).is_err());
    }
}

#[test]
fn fixed_placement_preserves_duplicates_and_negative_chunk_boundaries() {
    let feature = feature(0);
    let mut random = DecorationRandom::new(42);
    let mut env = Environment;
    let mut cursor = feature.positions([-1, 0, -1], 0, 256).unwrap();
    assert_eq!(
        cursor.next(&mut random, &mut env).unwrap(),
        Some([-16, 5, -16])
    );
    assert_eq!(
        cursor.next(&mut random, &mut env).unwrap(),
        Some([-1, 9, -1])
    );
    assert_eq!(cursor.next(&mut random, &mut env).unwrap(), None);
    let mut cursor = feature.positions([100, 0, 0], 0, 256).unwrap();
    assert_eq!(
        cursor.next(&mut random, &mut env).unwrap(),
        Some([100, 49, 0])
    );
    assert_eq!(
        cursor.next(&mut random, &mut env).unwrap(),
        Some([100, 49, 0])
    );
    assert_eq!(
        cursor.next(&mut random, &mut env).unwrap(),
        Some([101, 50, 1])
    );
    assert_eq!(cursor.next(&mut random, &mut env).unwrap(), None);
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java fixed placement oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    origin: usize,
    pipeline: i32,
    seed: i64,
    result: bool,
    next: i64,
    positions: Vec<([i32; 3], i32)>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn fixed_feature_placer_matches_java() {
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
    let source = temp.path().join("FixedPlacementOracle.java");
    std::fs::write(&source, include_str!("java/FixedPlacementOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("FixedPlacementOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", origin, pipeline, seed, result, next] => cases.push(Case {
                origin: origin.parse().unwrap(),
                pipeline: pipeline.parse().unwrap(),
                seed: seed.parse().unwrap(),
                result: result.parse().unwrap(),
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
    assert_eq!(cases.len(), 180);
    for (index, case) in cases.iter().enumerate() {
        let feature = feature(case.pipeline);
        let mut env = Environment;
        let mut random = DecorationRandom::new(case.seed);
        let mut cursor = feature.positions(ORIGINS[case.origin], 0, 256).unwrap();
        let mut positions = Vec::new();
        while let Some(pos) = cursor.next(&mut random, &mut env).unwrap() {
            positions.push((pos, random.next_int_bound(101).unwrap()));
        }
        assert_eq!(!positions.is_empty(), case.result, "result {index}");
        assert_eq!(positions, case.positions, "positions {index}");
        assert_eq!(random.next_long(), case.next, "random {index}");
    }
}
