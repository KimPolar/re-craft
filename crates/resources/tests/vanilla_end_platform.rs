use std::{collections::BTreeMap, path::PathBuf, process::Command};

use anyhow::Result;
use native_core::random::DecorationRandom;
use native_resources::end_platform_feature::{
    EndPlatformBlock, EndPlatformWorld, place_end_platform,
};
use serde_json::Value;

struct World {
    profile: i32,
    mode: i32,
    changes: BTreeMap<[i32; 3], &'static str>,
    events: Vec<String>,
}
impl World {
    fn state(&self, pos: [i32; 3]) -> &'static str {
        self.changes.get(&pos).copied().unwrap_or_else(|| {
            if self.profile == 0 {
                "minecraft:air"
            } else if self.profile == 1 {
                "minecraft:stone"
            } else {
                match (pos[0] ^ pos[1] ^ pos[2]) & 3 {
                    0 => "minecraft:air",
                    1 => "minecraft:obsidian",
                    2 => "minecraft:stone",
                    _ => "minecraft:water",
                }
            }
        })
    }
}

fn name(block: EndPlatformBlock) -> &'static str {
    match block {
        EndPlatformBlock::Air => "minecraft:air",
        EndPlatformBlock::Obsidian => "minecraft:obsidian",
    }
}

impl EndPlatformWorld for World {
    fn is_platform_block(&mut self, pos: [i32; 3], block: EndPlatformBlock) -> Result<bool> {
        let [x, y, z] = pos;
        let state = self.state(pos);
        self.events.push(format!("R {x} {y} {z} {state}"));
        Ok(state == name(block))
    }

    fn write_platform_block(&mut self, pos: [i32; 3], block: EndPlatformBlock) -> Result<bool> {
        let [x, y, z] = pos;
        let accepted = (0..16).contains(&y)
            && self.mode != 2
            && (self.mode == 0 || ((0..16).contains(&x) && (0..16).contains(&z)));
        let state = name(block);
        self.events
            .push(format!("W {x} {y} {z} {state} 3 {accepted}"));
        if accepted {
            self.changes.insert(pos, state);
        }
        Ok(accepted)
    }
}

#[test]
fn platform_reads_every_position_and_reports_success_when_writes_are_rejected() {
    let mut world = World {
        profile: 0,
        mode: 2,
        changes: BTreeMap::new(),
        events: Vec::new(),
    };
    assert!(place_end_platform(&mut world, [8, 8, 8]).unwrap());
    assert_eq!(
        world
            .events
            .iter()
            .filter(|event| event.starts_with("R "))
            .count(),
        100
    );
    assert_eq!(
        world
            .events
            .iter()
            .filter(|event| event.starts_with("W "))
            .count(),
        25
    );
    assert!(world.changes.is_empty());
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End platform oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    x: i32,
    y: i32,
    profile: i32,
    mode: i32,
    seed: i64,
    result: bool,
    next: i64,
    events: Vec<String>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn end_platforms_match_java() {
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
    let source = temp.path().join("EndPlatformOracle.java");
    std::fs::write(&source, include_str!("java/EndPlatformOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("EndPlatformOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", x, y, profile, mode, seed, result, next] => cases.push(Case {
                x: x.parse().unwrap(),
                y: y.parse().unwrap(),
                profile: profile.parse().unwrap(),
                mode: mode.parse().unwrap(),
                seed: seed.parse().unwrap(),
                result: result.parse().unwrap(),
                next: next.parse().unwrap(),
                events: Vec::new(),
            }),
            ["R" | "W", ..] => cases.last_mut().unwrap().events.push(line.into()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 324);
    for (index, case) in cases.iter().enumerate() {
        let mut world = World {
            profile: case.profile,
            mode: case.mode,
            changes: BTreeMap::new(),
            events: Vec::new(),
        };
        let mut random = DecorationRandom::new(case.seed);
        let result = place_end_platform(&mut world, [case.x, case.y, 8]).unwrap();
        assert_eq!(result, case.result, "result {index}");
        assert_eq!(world.events, case.events, "events {index}");
        assert_eq!(random.next_long(), case.next, "random {index}");
    }
}
