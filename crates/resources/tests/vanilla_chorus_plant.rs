use std::{collections::BTreeMap, path::PathBuf, process::Command};

use anyhow::Result;
use native_core::random::DecorationRandom;
use native_resources::chorus_plant_feature::{
    ChorusConnections, ChorusPlantWorld, place_chorus_plant,
};
use serde_json::Value;

#[derive(Clone, Copy)]
enum State {
    Air,
    EndStone,
    Stone,
    Plant(ChorusConnections),
    Flower(u8),
}

struct World {
    mode: usize,
    blocks: BTreeMap<[i32; 3], State>,
    events: Vec<String>,
}

impl World {
    fn new(mode: usize) -> Self {
        let mut blocks = BTreeMap::new();
        match mode {
            2 => {
                blocks.insert([0, 1, 0], State::Stone);
            }
            3 => {
                blocks.insert([1, 2, 0], State::Stone);
            }
            4 => {
                blocks.insert([0, 3, 0], State::Stone);
            }
            5 => {
                for x in -3..=3 {
                    for z in -3..=3 {
                        if (x * 7 + z * 11) % 9 == 0 {
                            blocks.insert([x, 3, z], State::Stone);
                        }
                    }
                }
            }
            9 => {
                blocks.insert([0, 0, 0], State::Stone);
            }
            _ => {}
        }
        Self {
            mode,
            blocks,
            events: Vec::new(),
        }
    }

    fn write(&mut self, pos: [i32; 3], state: State) -> Result<bool> {
        let accepted = self.mode != 8 && (self.mode != 6 || pos[0] >= 0);
        let block = match state {
            State::Plant(c) => format!(
                "minecraft:chorus_plant|down={};east={};north={};south={};up={};west={};",
                c.down, c.east, c.north, c.south, c.up, c.west
            ),
            State::Flower(age) => format!("minecraft:chorus_flower|age={age};"),
            _ => panic!("unexpected chorus write"),
        };
        self.events.push(format!(
            "W {} {} {} {block} 2 {accepted}",
            pos[0], pos[1], pos[2]
        ));
        if accepted {
            self.blocks.insert(pos, state);
        }
        Ok(accepted)
    }
}

impl ChorusPlantWorld for World {
    type State = State;

    fn block(&mut self, pos: [i32; 3]) -> Result<State> {
        Ok(self.blocks.get(&pos).copied().unwrap_or(if pos[1] == 0 {
            State::EndStone
        } else {
            State::Air
        }))
    }
    fn is_air(&mut self, state: &State) -> Result<bool> {
        Ok(matches!(state, State::Air))
    }
    fn is_chorus(&mut self, state: &State) -> Result<bool> {
        Ok(matches!(state, State::Plant(_) | State::Flower(_)))
    }
    fn supports_chorus(&mut self, state: &State) -> Result<bool> {
        Ok(if self.mode == 9 {
            matches!(state, State::Stone)
        } else {
            self.mode != 1 && matches!(state, State::EndStone)
        })
    }
    fn write_plant(&mut self, pos: [i32; 3], connections: ChorusConnections) -> Result<bool> {
        self.write(pos, State::Plant(connections))
    }
    fn write_flower(&mut self, pos: [i32; 3], age: u8) -> Result<bool> {
        self.write(pos, State::Flower(age))
    }
}

#[test]
fn chorus_without_air_or_active_support_does_not_consume_randomness() -> Result<()> {
    for mode in [1, 2] {
        let mut world = World::new(mode);
        let mut random = DecorationRandom::new(42);
        assert!(!place_chorus_plant(&mut world, &mut random, [0, 1, 0])?);
        assert!(world.events.is_empty());
        assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
    }
    Ok(())
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java chorus oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn chorus_plant_generation_matches_java() -> Result<()> {
    #[derive(Default)]
    struct Case {
        mode: usize,
        seed: i64,
        placed: bool,
        next: i64,
        events: Vec<String>,
    }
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
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    assert_eq!(manifest["id"], "26.3");
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for lib in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let cp = std::env::join_paths(paths)?;
    let source = temp.path().join("ChorusPlantOracle.java");
    std::fs::write(&source, include_str!("java/ChorusPlantOracle.java"))?;
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("ChorusPlantOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["D", "north", "east", "south", "west"] => {}
            ["C", mode, seed, placed, next] => cases.push(Case {
                mode: mode.parse()?,
                seed: seed.parse()?,
                placed: placed.parse()?,
                next: next.parse()?,
                ..Case::default()
            }),
            ["W", ..] => cases.last_mut().unwrap().events.push(line.into()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 110);
    let mut writes = 0;
    for case in cases {
        let mut world = World::new(case.mode);
        let mut random = DecorationRandom::new(case.seed);
        let origin = if case.mode == 10 {
            [i32::MAX, 1, i32::MIN]
        } else {
            [0, 1, 0]
        };
        assert_eq!(
            place_chorus_plant(&mut world, &mut random, origin)?,
            case.placed,
            "mode {} seed {}",
            case.mode,
            case.seed
        );
        assert_eq!(
            random.next_long(),
            case.next,
            "mode {} seed {}",
            case.mode,
            case.seed
        );
        assert_eq!(
            world.events, case.events,
            "mode {} seed {}",
            case.mode, case.seed
        );
        writes += world.events.len();
    }
    assert_eq!(writes, 6275);
    Ok(())
}
