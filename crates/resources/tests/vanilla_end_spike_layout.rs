use std::{path::PathBuf, process::Command};

use native_resources::end_spike_feature::{EndSpike, end_spikes_for_seed};
use serde_json::Value;

#[test]
fn spike_layout_contains_each_height_and_two_guarded_spikes() {
    for seed in [0, 42, -1, i64::MIN, i64::MAX] {
        let spikes = end_spikes_for_seed(seed);
        let mut heights = spikes.map(|spike| spike.height);
        heights.sort_unstable();
        assert_eq!(heights, [76, 79, 82, 85, 88, 91, 94, 97, 100, 103]);
        assert_eq!(spikes.iter().filter(|spike| spike.guarded).count(), 2);
        assert_eq!(spikes[5].center_z, -1);
    }
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End spike layout oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    seed: i64,
    spikes: Vec<(EndSpike, [bool; 6])>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn end_spike_layouts_match_java() {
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
    let source = temp.path().join("EndSpikeLayoutOracle.java");
    std::fs::write(&source, include_str!("java/EndSpikeLayoutOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-Xmx512m")
        .arg("-classpath")
        .arg(&cp)
        .arg("EndSpikeLayoutOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", seed] => cases.push(Case {
                seed: seed.parse().unwrap(),
                spikes: Vec::new(),
            }),
            [
                "S",
                x,
                z,
                radius,
                height,
                guarded,
                center,
                other,
                first,
                last,
                before_x,
                before_z,
            ] => {
                cases.last_mut().unwrap().spikes.push((
                    EndSpike {
                        center_x: x.parse().unwrap(),
                        center_z: z.parse().unwrap(),
                        radius: radius.parse().unwrap(),
                        height: height.parse().unwrap(),
                        guarded: guarded.parse().unwrap(),
                    },
                    [
                        center.parse().unwrap(),
                        other.parse().unwrap(),
                        first.parse().unwrap(),
                        last.parse().unwrap(),
                        before_x.parse().unwrap(),
                        before_z.parse().unwrap(),
                    ],
                ));
            }
            _ => {}
        }
    }
    assert_eq!(cases.len(), 2054);
    for case in cases {
        assert_eq!(case.spikes.len(), 10);
        for (actual, (expected, checks)) in
            end_spikes_for_seed(case.seed).into_iter().zip(case.spikes)
        {
            assert_eq!(actual, expected, "seed {}", case.seed);
            let x = actual.center_x.div_euclid(16) * 16;
            let z = actual.center_z.div_euclid(16) * 16;
            let origins = [
                [actual.center_x, 0, actual.center_z],
                [actual.center_x + 16, 0, actual.center_z - 16],
                [x, 0, z],
                [x + 15, 0, z + 15],
                [x - 1, 0, z],
                [x, 0, z - 1],
            ];
            assert_eq!(
                origins.map(|origin| actual.is_center_within_chunk(origin)),
                checks,
                "chunk checks for seed {} and {actual:?}",
                case.seed
            );
        }
    }
}
