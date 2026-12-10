use std::{path::PathBuf, process::Command};

use native_persistence::{generated_end_crystal, nbt::Tag};
use native_resources::end_spike_feature::EndSpikeCrystal;
use serde_json::Value;

fn crystal() -> EndSpikeCrystal {
    EndSpikeCrystal {
        position: [-33.5, 104.0, 24.5],
        yaw: 0.0,
        invulnerable: false,
        beam_target: None,
    }
}

#[test]
fn end_crystal_rejects_non_finite_values() {
    let mut value = crystal();
    value.position[0] = f64::NAN;
    assert!(generated_end_crystal::encode(&value, [0; 4]).is_err());
    value.position[0] = 0.0;
    value.yaw = f32::INFINITY;
    assert!(generated_end_crystal::encode(&value, [0; 4]).is_err());
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End crystal NBT oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn assert_compound_matches(actual: &Tag, expected: &Tag, index: usize) {
    let (Tag::Compound(actual), Tag::Compound(expected)) = (actual, expected) else {
        panic!("case {index}: entity data is not a compound");
    };
    assert_eq!(actual.len(), expected.len(), "field count {index}");
    for (key, expected) in expected {
        let (_, actual) = actual
            .iter()
            .find(|(name, _)| name == key)
            .unwrap_or_else(|| panic!("case {index}: missing field {}", key.to_string_lossy()));
        assert!(
            actual.exact_eq(expected),
            "case {index}: field {} differs: {actual:?} versus {expected:?}",
            key.to_string_lossy()
        );
    }
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn generated_end_crystal_nbt_matches_java_protochunk() {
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
    let source = temp.path().join("EndCrystalNbtOracle.java");
    std::fs::write(&source, include_str!("java/EndCrystalNbtOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("EndCrystalNbtOracle")
        .arg(temp.path()));
    let uuid = [
        0x01234567_u32 as i32,
        0x89ab4cde_u32 as i32,
        0x81234567_u32 as i32,
        0x89abcdef_u32 as i32,
    ];
    let mut index = 0;
    for invulnerable in [false, true] {
        for beam in [false, true] {
            for yaw in [0.0_f32, 59.307716, 268.35556] {
                let actual = generated_end_crystal::encode(
                    &EndSpikeCrystal {
                        invulnerable,
                        beam_target: beam.then_some([3, 99, -11]),
                        yaw,
                        ..crystal()
                    },
                    uuid,
                )
                .unwrap();
                let bytes = std::fs::read(temp.path().join(format!("{index}.nbt"))).unwrap();
                let expected = native_persistence::nbt::read(&bytes).unwrap();
                assert_compound_matches(&actual, &expected.value, index);
                index += 1;
            }
        }
    }
    assert_eq!(index, 12);
}
