use std::{path::PathBuf, process::Command};

use native_persistence::{generated_end_gateway, nbt::Tag};
use serde_json::Value;

fn assert_compound_matches(actual: &Tag, expected: &Tag, case: usize) {
    let (Tag::Compound(actual), Tag::Compound(expected)) = (actual, expected) else {
        panic!("case {case}: gateway data is not a compound");
    };
    assert_eq!(actual.len(), expected.len(), "field count for case {case}");
    for (key, expected) in expected {
        let (_, actual) = actual
            .iter()
            .find(|(name, _)| name == key)
            .unwrap_or_else(|| panic!("case {case}: missing field {}", key.to_string_lossy()));
        assert!(
            actual.exact_eq(expected),
            "case {case}: field {} differs: {actual:?} versus {expected:?}",
            key.to_string_lossy()
        );
    }
}

#[test]
fn pending_gateway_contains_only_the_java_placeholder_fields() {
    let expected = Tag::Compound(vec![
        ("id".into(), Tag::String("DUMMY".into())),
        ("x".into(), Tag::Int(-17)),
        ("y".into(), Tag::Int(-64)),
        ("z".into(), Tag::Int(1024)),
    ]);
    assert_compound_matches(
        &generated_end_gateway::pending([-17, -64, 1024]),
        &expected,
        0,
    );
}

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End gateway NBT oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn generated_end_gateway_nbt_matches_java() {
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
    let source = temp.path().join("EndGatewayNbtOracle.java");
    std::fs::write(&source, include_str!("java/EndGatewayNbtOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("EndGatewayNbtOracle")
        .arg(temp.path()));
    let mut case = 0;
    for pos in [[8, 8, 8], [-17, -64, 1024]] {
        for has_exit in [false, true] {
            for exact in [false, true] {
                let actual =
                    generated_end_gateway::live(pos, has_exit.then_some([100, 50, 0]), exact);
                let bytes = std::fs::read(temp.path().join(format!("{case}.nbt"))).unwrap();
                let expected = native_persistence::nbt::read(&bytes).unwrap();
                assert_compound_matches(&actual, &expected.value, case);
                case += 1;
            }
        }
    }
    assert_eq!(case, 8);
}
