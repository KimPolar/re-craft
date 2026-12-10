use std::{path::PathBuf, process::Command};

use native_resources::end_spike_feature::{EndSpike, EndSpikeFeature, end_spikes_for_seed};
use serde_json::{Value, json};

fn inputs() -> Vec<Value> {
    vec![
        json!({"spikes":[]}),
        json!({"spikes":[{}]}),
        json!({"spikes":[{"centerX":-17,"centerZ":16,"radius":4,"height":99,"guarded":true},{}],
               "crystal_invulnerable":true,"crystal_beam_target":[-1,100,15]}),
        json!({"spikes":[],"crystal_invulnerable":false,"crystal_beam_target":[0,0,0],"extra":1}),
        json!({}),
        json!({"spikes":"invalid"}),
        json!({"spikes":[{"radius":"invalid"}]}),
        json!({"spikes":[],"crystal_invulnerable":"invalid"}),
        json!({"spikes":[],"crystal_beam_target":[1,2]}),
        json!({"spikes":[{"centerX":2147483648_i64}]}),
    ]
}

#[test]
fn spike_config_uses_defaults_and_fails_closed_for_unsupported_numbers() {
    let default = EndSpikeFeature::decode(&json!({"spikes":[{}]})).unwrap();
    assert_eq!(default.spikes[0].center_x, 0);
    assert_eq!(default.spikes[0].height, 0);
    assert!(!default.crystal_invulnerable);
    assert!(default.has_spike_in_chunk(42, [15, 0, 15]));
    assert!(!default.has_spike_in_chunk(42, [-1, 0, 15]));
    assert!(EndSpikeFeature::decode(&json!({"spikes":[{"height":1.25}]})).is_err());

    let vanilla = EndSpikeFeature::decode(&json!({"spikes":[]})).unwrap();
    let first = end_spikes_for_seed(42)[0];
    assert!(vanilla.has_spike_in_chunk(42, [first.center_x, 0, first.center_z]));
    assert!(!vanilla.has_spike_in_chunk(42, [100, 0, 0]));
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End spike config oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn end_spike_configs_match_java() {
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
    let source = temp.path().join("EndSpikeConfigOracle.java");
    std::fs::write(&source, include_str!("java/EndSpikeConfigOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("EndSpikeConfigOracle"));
    let values = inputs();
    let mut expected = Vec::<Option<EndSpikeFeature>>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", index, present] => {
                assert_eq!(index.parse::<usize>().unwrap(), expected.len());
                expected.push(if *present == "true" {
                    Some(EndSpikeFeature {
                        spikes: Vec::new(),
                        crystal_invulnerable: false,
                        beam_target: None,
                    })
                } else {
                    None
                });
            }
            ["F", invulnerable, beam, _count] => {
                let feature = expected.last_mut().unwrap().as_mut().unwrap();
                feature.crystal_invulnerable = invulnerable.parse().unwrap();
                if *beam != "none" {
                    let coordinates: Vec<i32> =
                        beam.split(',').map(|v| v.parse().unwrap()).collect();
                    feature.beam_target = Some(coordinates.try_into().unwrap());
                }
            }
            ["S", x, z, radius, height, guarded] => {
                expected
                    .last_mut()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .spikes
                    .push(EndSpike {
                        center_x: x.parse().unwrap(),
                        center_z: z.parse().unwrap(),
                        radius: radius.parse().unwrap(),
                        height: height.parse().unwrap(),
                        guarded: guarded.parse().unwrap(),
                    });
            }
            _ => {}
        }
    }
    assert_eq!(expected.len(), values.len());
    for (index, (value, expected)) in values.iter().zip(expected).enumerate() {
        let actual = EndSpikeFeature::decode(value);
        assert_eq!(actual.is_ok(), expected.is_some(), "validity {index}");
        if let Some(expected) = expected {
            assert_eq!(actual.unwrap(), expected, "config {index}");
        }
    }
}
