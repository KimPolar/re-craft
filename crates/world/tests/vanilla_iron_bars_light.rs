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
fn iron_bar_light_rejects_invalid_states() {
    let air = state("air", &[]);
    let missing = state("iron_bars", &[]);
    assert_eq!(same_light_behavior(&missing, &air), None);
    let invalid = state(
        "iron_bars",
        &[
            ("north", "false"),
            ("south", "false"),
            ("east", "false"),
            ("west", "false"),
            ("waterlogged", "invalid"),
        ],
    );
    assert_eq!(same_light_behavior(&invalid, &air), None);
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java iron bars oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn iron_bar_light_and_generation_metadata_match_java() {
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
    let source = temp.path().join("IronBarsLightOracle.java");
    std::fs::write(&source, include_str!("java/IronBarsLightOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("IronBarsLightOracle"));
    let air = state("air", &[]);
    let water = state("water", &[("level", "0")]);
    let mut count = 0;
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [
            "S",
            north,
            south,
            east,
            west,
            waterlogged,
            opacity,
            emission,
            shape,
            occludes,
            replaceable,
            block_entity,
            poi,
            post,
        ] = fields.as_slice()
        else {
            continue;
        };
        count += 1;
        let bars = state(
            "iron_bars",
            &[
                ("north", north),
                ("south", south),
                ("east", east),
                ("west", west),
                ("waterlogged", waterlogged),
            ],
        );
        assert_eq!(*emission, "0");
        for value in [shape, occludes, replaceable, block_entity, poi, post] {
            assert_eq!(*value, "false");
        }
        let expected: u8 = opacity.parse().unwrap();
        let comparison = if *waterlogged == "true" { &water } else { &air };
        assert_eq!(same_light_behavior(&bars, comparison), Some(true));
        assert_eq!(
            skips_light_check_for_edit(&bars, &air),
            Some(*waterlogged == "false")
        );
        for direction in [
            [1, 0, 0],
            [-1, 0, 0],
            [0, 1, 0],
            [0, -1, 0],
            [0, 0, 1],
            [0, 0, -1],
        ] {
            assert_eq!(light_dampening_into(&air, &bars, direction), Some(expected));
        }
    }
    assert_eq!(count, 32);
}
