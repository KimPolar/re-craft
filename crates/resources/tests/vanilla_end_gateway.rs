use std::{path::PathBuf, process::Command};

use anyhow::Result;
use native_core::random::DecorationRandom;
use native_resources::end_gateway_feature::{EndGatewayBlock, EndGatewayFeature, EndGatewayWorld};
use serde_json::{Value, json};

struct World {
    origin: [i32; 3],
    mode: i32,
    entity: bool,
    exit: Option<[i32; 3]>,
    exact: bool,
    events: Vec<String>,
}

impl World {
    fn new(origin: [i32; 3], mode: i32) -> Self {
        Self {
            origin,
            mode,
            entity: mode == 3,
            exit: None,
            exact: false,
            events: Vec::new(),
        }
    }

    fn finish(mut self) -> Vec<String> {
        if self.entity {
            let [x, y, z] = self.origin;
            let exit = self
                .exit
                .map_or_else(|| "none".to_owned(), |[x, y, z]| format!("{x},{y},{z}"));
            self.events.push(format!(
                "N minecraft:end_gateway {x} {y} {z} 0 {} {exit}",
                self.exact
            ));
        }
        self.events
    }
}

impl EndGatewayWorld for World {
    fn write_gateway_block(&mut self, [x, y, z]: [i32; 3], block: EndGatewayBlock) -> Result<bool> {
        let accepted = (0..16).contains(&y)
            && self.mode < 2
            && (self.mode == 0 || ((0..16).contains(&x) && (0..16).contains(&z)));
        let name = match block {
            EndGatewayBlock::Air => "minecraft:air",
            EndGatewayBlock::Bedrock => "minecraft:bedrock",
            EndGatewayBlock::Gateway => "minecraft:end_gateway",
        };
        self.events
            .push(format!("W {x} {y} {z} {name} 3 {accepted}"));
        if accepted && block == EndGatewayBlock::Gateway {
            self.entity = true;
            self.exit = None;
            self.exact = false;
        }
        Ok(accepted)
    }

    fn configure_gateway_exit(
        &mut self,
        [x, y, z]: [i32; 3],
        exit: [i32; 3],
        exact: bool,
    ) -> Result<()> {
        self.events.push(format!("G {x} {y} {z} {}", self.entity));
        if self.entity {
            self.exit = Some(exit);
            self.exact = exact;
        }
        Ok(())
    }
}

#[test]
fn gateway_config_and_coordinate_validation_fail_closed() {
    assert!(EndGatewayFeature::decode(&json!({})).is_err());
    assert!(EndGatewayFeature::decode(&json!({"exact":true,"exit":[0,1]})).is_err());
    assert!(EndGatewayFeature::decode(&json!({"exact":true,"exit":[0,1.5,2]})).is_err());
    let feature = EndGatewayFeature::decode(&json!({"exact":true,"exit":[100,50,0]})).unwrap();
    let mut world = World::new([i32::MAX, 0, 0], 0);
    assert!(feature.place(&mut world, [i32::MAX, 0, 0]).is_err());
    assert!(world.events.is_empty());
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End gateway oracle failed: {}\n{}",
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
    exit: bool,
    exact: bool,
    seed: i64,
    placed: bool,
    next: i64,
    events: Vec<String>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn end_gateway_features_match_java() {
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
    let source = temp.path().join("EndGatewayOracle.java");
    std::fs::write(&source, include_str!("java/EndGatewayOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-Xmx512m")
        .arg("-classpath")
        .arg(&cp)
        .arg("EndGatewayOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", x, y, mode, exit, exact, seed, placed, next] => cases.push(Case {
                x: x.parse().unwrap(),
                y: y.parse().unwrap(),
                mode: mode.parse().unwrap(),
                exit: exit.parse().unwrap(),
                exact: exact.parse().unwrap(),
                seed: seed.parse().unwrap(),
                placed: placed.parse().unwrap(),
                next: next.parse().unwrap(),
                events: Vec::new(),
            }),
            ["W" | "G" | "N", ..] => cases.last_mut().unwrap().events.push(line.into()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 576);
    for (index, case) in cases.into_iter().enumerate() {
        let origin = [case.x, case.y, 8];
        let mut world = World::new(origin, case.mode);
        let feature = EndGatewayFeature {
            exit: case.exit.then_some([100, 50, 0]),
            exact: case.exact,
        };
        let mut random = DecorationRandom::new(case.seed);
        assert_eq!(
            feature.place(&mut world, origin).unwrap(),
            case.placed,
            "case {index}"
        );
        assert_eq!(random.next_long(), case.next, "random {index}");
        let actual = world.finish();
        assert_eq!(actual, case.events, "events {index}");
    }
}
