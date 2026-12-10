use std::{path::PathBuf, process::Command};

use anyhow::Result;
use native_core::random::DecorationRandom;
use native_resources::end_spike_feature::{
    EndSpike, EndSpikeBlock, EndSpikeCrystal, EndSpikeWorld, place_end_spikes,
};
use serde_json::Value;

struct World {
    min_y: i32,
    mode: i32,
    create_crystal: bool,
    events: Vec<String>,
}

impl World {
    fn accepted(&self, pos: [i32; 3]) -> bool {
        self.mode != 2
            && (self.mode != 1 || (pos[0].div_euclid(16) == 0 && pos[2].div_euclid(16) == 0))
    }

    fn record(&mut self, [x, y, z]: [i32; 3], state: &str) -> bool {
        let accepted = self.accepted([x, y, z]);
        self.events
            .push(format!("W {x} {y} {z} {state} {accepted}"));
        accepted
    }
}

impl EndSpikeWorld for World {
    fn min_y(&self) -> i32 {
        self.min_y
    }

    fn write_spike_block(&mut self, pos: [i32; 3], block: EndSpikeBlock) -> Result<bool> {
        let state = match block {
            EndSpikeBlock::Air => "minecraft:air|".to_owned(),
            EndSpikeBlock::Obsidian => "minecraft:obsidian|".to_owned(),
            EndSpikeBlock::Bedrock => "minecraft:bedrock|".to_owned(),
            EndSpikeBlock::IronBars {
                north,
                south,
                west,
                east,
            } => format!(
                "minecraft:iron_bars|east={east};north={north};south={south};waterlogged=false;west={west};"
            ),
        };
        Ok(self.record(pos, &state))
    }

    fn create_end_crystal(&mut self) -> Result<bool> {
        Ok(self.create_crystal)
    }

    fn add_end_crystal(&mut self, crystal: EndSpikeCrystal) -> Result<bool> {
        let [x, y, z] = crystal.position;
        let target = crystal
            .beam_target
            .map_or_else(|| "none".to_owned(), |[x, y, z]| format!("{x},{y},{z}"));
        self.events.push(format!(
            "E {x:.1} {y:.1} {z:.1} {} {} {target}",
            crystal.yaw.to_bits() as i32,
            crystal.invulnerable
        ));
        Ok(self.mode != 5)
    }

    fn write_spike_fire(&mut self, pos: [i32; 3]) -> Result<bool> {
        Ok(self.record(
            pos,
            "minecraft:fire|age=0;east=false;north=false;south=false;up=false;west=false;",
        ))
    }
}

fn spike(variant: i32, guarded: bool) -> EndSpike {
    EndSpike {
        center_x: 15,
        center_z: 8,
        radius: if variant == 0 { 2 } else { 5 },
        height: if variant == 0 { 76 } else { 103 },
        guarded,
    }
}

#[test]
fn disabled_crystal_consumes_no_randomness_and_skips_its_final_blocks() {
    let mut world = World {
        min_y: 64,
        mode: 0,
        create_crystal: false,
        events: Vec::new(),
    };
    let mut random = DecorationRandom::new(42);
    assert!(
        place_end_spikes(
            &mut world,
            &mut random,
            [15, 0, 8],
            0,
            &[spike(0, false)],
            false,
            None,
        )
        .unwrap()
    );
    assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
    assert!(world.events.iter().all(|event| !event.starts_with("E ")));
    assert!(
        world
            .events
            .iter()
            .all(|event| !event.contains("minecraft:bedrock|"))
    );
    assert!(
        world
            .events
            .iter()
            .all(|event| !event.contains("minecraft:fire|"))
    );
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java End spike feature oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    variant: i32,
    guarded: bool,
    mode: i32,
    seed: i64,
    placed: bool,
    next: i64,
    events: Vec<String>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn end_spike_features_match_java() {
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
    let source = temp.path().join("EndSpikeFeatureOracle.java");
    std::fs::write(&source, include_str!("java/EndSpikeFeatureOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-Xmx768m")
        .arg("-classpath")
        .arg(&cp)
        .arg("EndSpikeFeatureOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", variant, guarded, mode, seed, placed, next] => cases.push(Case {
                variant: variant.parse().unwrap(),
                guarded: guarded.parse().unwrap(),
                mode: mode.parse().unwrap(),
                seed: seed.parse().unwrap(),
                placed: placed.parse().unwrap(),
                next: next.parse().unwrap(),
                events: Vec::new(),
            }),
            ["W" | "E", ..] => cases.last_mut().unwrap().events.push(line.into()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 48);
    for (index, case) in cases.into_iter().enumerate() {
        let mut world = World {
            min_y: if case.variant == 0 { 0 } else { 64 },
            mode: case.mode,
            create_crystal: case.mode != 4,
            events: Vec::new(),
        };
        let mut random = DecorationRandom::new(case.seed);
        let origin_x = if case.mode == 3 { 31 } else { 15 };
        let beam = case.guarded.then_some([3, 99, -11]);
        let result = place_end_spikes(
            &mut world,
            &mut random,
            [origin_x, 0, 8],
            0,
            &[spike(case.variant, case.guarded)],
            case.guarded,
            beam,
        )
        .unwrap();
        assert_eq!(result, case.placed, "result {index}");
        assert_eq!(world.events.len(), case.events.len(), "event count {index}");
        for (event_index, (actual, expected)) in world.events.iter().zip(&case.events).enumerate() {
            assert_eq!(actual, expected, "case {index}, event {event_index}");
        }
        assert_eq!(random.next_long(), case.next, "random {index}");
    }
}
