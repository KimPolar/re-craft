use std::{path::PathBuf, process::Command};

use anyhow::Result;
use native_core::random::DecorationRandom;
use native_resources::end_island_feature::{EndIslandWorld, place_end_island};
use serde_json::Value;

struct World {
    mode: i32,
    events: Vec<String>,
}
impl EndIslandWorld for World {
    fn write_end_stone(&mut self, [x, y, z]: [i32; 3]) -> Result<bool> {
        let accepted = (0..16).contains(&y)
            && self.mode != 2
            && (self.mode == 0 || ((0..16).contains(&x) && (0..16).contains(&z)));
        self.events
            .push(format!("W {x} {y} {z} minecraft:end_stone 3 {accepted}"));
        Ok(accepted)
    }
}

#[test]
fn island_reports_success_when_every_write_is_rejected() {
    let mut world = World {
        mode: 2,
        events: Vec::new(),
    };
    assert!(place_end_island(&mut world, &mut DecorationRandom::new(42), [8, 8, 8]).unwrap());
    assert!(!world.events.is_empty());
    assert!(world.events.iter().all(|event| event.ends_with(" false")));
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End island oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    x: i32,
    y: i32,
    mode: i32,
    seed: i64,
    placed: bool,
    next: i64,
    events: Vec<String>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn end_islands_match_java() {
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
    let source = temp.path().join("EndIslandOracle.java");
    std::fs::write(&source, include_str!("java/EndIslandOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("EndIslandOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", x, y, mode, seed, placed, next] => cases.push(Case {
                x: x.parse().unwrap(),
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
    assert_eq!(cases.len(), 336);
    assert!(
        cases
            .iter()
            .any(|case| case.mode == 2 && case.placed && !case.events.is_empty())
    );
    for (index, case) in cases.iter().enumerate() {
        let mut world = World {
            mode: case.mode,
            events: Vec::new(),
        };
        let mut random = DecorationRandom::new(case.seed);
        let result = place_end_island(&mut world, &mut random, [case.x, case.y, 8]).unwrap();
        assert_eq!(result, case.placed, "case {index}");
        assert_eq!(world.events, case.events, "case {index}");
        assert_eq!(random.next_long(), case.next, "case {index}");
    }
}
