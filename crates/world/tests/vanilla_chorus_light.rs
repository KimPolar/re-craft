use std::{collections::BTreeMap, path::PathBuf, process::Command};

use native_world::{
    block_light::{light_dampening_into, same_light_behavior, skips_light_check_for_edit},
    loaded::BlockState,
};
use serde_json::Value;

fn state(name: &str, properties: &[(&str, &str)]) -> BlockState {
    BlockState {
        name: format!("minecraft:{name}"),
        properties: properties
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect::<BTreeMap<_, _>>(),
    }
}

#[test]
fn chorus_light_rejects_noncanonical_states() {
    let air = state("air", &[]);
    assert_eq!(same_light_behavior(&state("chorus_plant", &[]), &air), None);
    for age in ["-1", "6", "05", "invalid"] {
        assert_eq!(
            same_light_behavior(&state("chorus_flower", &[("age", age)]), &air),
            None
        );
    }
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java chorus light oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn chorus_light_and_generation_metadata_match_java() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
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
    let source = temp.path().join("ChorusLightOracle.java");
    std::fs::write(&source, include_str!("java/ChorusLightOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("ChorusLightOracle"));
    let air = state("air", &[]);
    let water = state("water", &[("level", "0")]);
    let mut counts = [0, 0];
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [
            "S",
            kind,
            props,
            opacity,
            emission,
            shape,
            occludes,
            replaceable,
            entity,
            poi,
            post,
        ] = fields.as_slice()
        else {
            continue;
        };
        assert_eq!((*opacity, *emission), ("1", "0"));
        for field in [shape, occludes, replaceable, entity, poi, post] {
            assert_eq!(*field, "false");
        }
        let properties: Vec<_> = props
            .split(';')
            .filter(|part| !part.is_empty())
            .map(|part| part.split_once('=').unwrap())
            .collect();
        let block = match *kind {
            "plant" => {
                counts[0] += 1;
                state("chorus_plant", &properties)
            }
            "flower" => {
                counts[1] += 1;
                state("chorus_flower", &properties)
            }
            _ => panic!("unexpected chorus state"),
        };
        assert_eq!(same_light_behavior(&block, &water), Some(true));
        assert_eq!(skips_light_check_for_edit(&block, &water), Some(true));
        assert_eq!(skips_light_check_for_edit(&block, &air), Some(false));
        for direction in [
            [1, 0, 0],
            [-1, 0, 0],
            [0, 1, 0],
            [0, -1, 0],
            [0, 0, 1],
            [0, 0, -1],
        ] {
            assert_eq!(light_dampening_into(&air, &block, direction), Some(1));
        }
    }
    assert_eq!(counts, [64, 6]);
}
