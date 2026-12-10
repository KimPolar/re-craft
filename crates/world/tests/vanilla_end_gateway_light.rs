use std::{collections::BTreeMap, path::PathBuf, process::Command};

use native_world::{
    block_light::{
        light_change, light_dampening_into, same_light_behavior, skips_light_check_for_edit,
    },
    loaded::BlockState,
};
use serde_json::Value;

fn state(name: &str) -> BlockState {
    BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    }
}

#[test]
fn gateway_light_rejects_noncanonical_states() {
    let mut gateway = state("end_gateway");
    gateway.properties.insert("extra".into(), "true".into());
    assert_eq!(same_light_behavior(&gateway, &state("air")), None);
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End gateway light oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn gateway_light_and_generation_metadata_match_java() {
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
    let source = temp.path().join("EndGatewayLightOracle.java");
    std::fs::write(&source, include_str!("java/EndGatewayLightOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("EndGatewayLightOracle"));
    let line = output.lines().find(|line| line.starts_with("S ")).unwrap();
    let fields: Vec<_> = line.split_whitespace().collect();
    assert_eq!(
        fields,
        [
            "S", "1", "15", "false", "false", "false", "true", "false", "false"
        ]
    );
    let gateway = state("end_gateway");
    let air = state("air");
    assert_eq!(same_light_behavior(&gateway, &gateway), Some(true));
    assert_eq!(same_light_behavior(&gateway, &air), Some(false));
    assert_eq!(skips_light_check_for_edit(&gateway, &air), Some(false));
    assert_eq!(light_change(&gateway, &air).unwrap().radius(), 14);
    assert_eq!(light_change(&air, &gateway).unwrap().radius(), 14);
    for direction in [
        [1, 0, 0],
        [-1, 0, 0],
        [0, 1, 0],
        [0, -1, 0],
        [0, 0, 1],
        [0, 0, -1],
    ] {
        assert_eq!(light_dampening_into(&air, &gateway, direction), Some(1));
        assert_eq!(light_dampening_into(&gateway, &air, direction), Some(0));
    }
}
