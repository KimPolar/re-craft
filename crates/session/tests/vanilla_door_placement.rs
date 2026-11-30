use std::{collections::BTreeMap, io::Read, path::PathBuf, process::Command};

use anyhow::{Context, Result, ensure};
use glam::{DVec3, IVec3};
use native_session::door_placement::{self, DoorItem};
use native_world::loaded::BlockState;

fn state(name: &str, properties: &[(&str, &str)]) -> BlockState {
    BlockState {
        name: name.into(),
        properties: properties
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect(),
    }
}

fn lower(kind: usize) -> BlockState {
    match kind {
        1 => state("minecraft:stone", &[]),
        2..=4 => state(
            if kind == 4 {
                "minecraft:birch_door"
            } else {
                "minecraft:oak_door"
            },
            &[
                ("facing", "north"),
                ("half", if kind == 3 { "upper" } else { "lower" }),
                ("hinge", "left"),
                ("open", "false"),
                ("powered", "false"),
            ],
        ),
        _ => state("minecraft:air", &[]),
    }
}

fn upper(kind: usize) -> BlockState {
    match kind {
        1 => state("minecraft:stone", &[]),
        2 => state(
            "minecraft:oak_slab",
            &[("type", "bottom"), ("waterlogged", "false")],
        ),
        _ => state("minecraft:air", &[]),
    }
}

fn direction_name(value: &str) -> u8 {
    match value {
        "north" => 2,
        "south" => 3,
        "west" => 4,
        "east" => 5,
        _ => panic!("unknown horizontal direction {value}"),
    }
}

fn flag(value: &str) -> u8 {
    match value {
        "false" => 0,
        "true" => 1,
        _ => panic!("invalid flag {value}"),
    }
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn door_and_trapdoor_placement_matches_java() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    native_resources::packs::ResourceStack::open(&game)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let temp = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("missing libraries")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("DoorPlacementOracle.java");
    let states = temp.path().join("states.bin");
    let items = temp.path().join("items.txt");
    std::fs::write(&source, include_str!("java/DoorPlacementOracle.java"))?;
    let compile = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("DoorPlacementOracle")
        .arg(&states)
        .arg(&items)
        .output()?;
    ensure!(
        run.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let mut expected = std::io::Cursor::new(std::fs::read(states)?);
    let looks = [IVec3::NEG_Z, IVec3::X, IVec3::Z, IVec3::NEG_X];
    let fractions = [0.25, 0.5, f64::from_bits(0.5_f64.to_bits() + 1), 0.75];
    let mut door_count = 0;
    for look in looks {
        let right_offset = IVec3::new(-look.z, 0, look.x);
        let left_offset = -right_offset;
        for x in fractions {
            for z in fractions {
                for left in 0..5 {
                    for right in 0..5 {
                        for left_high in 0..3 {
                            for right_high in 0..3 {
                                let neighbors = BTreeMap::from([
                                    (left_offset.to_array(), lower(left)),
                                    (right_offset.to_array(), lower(right)),
                                    ((left_offset + IVec3::Y).to_array(), upper(left_high)),
                                    ((right_offset + IVec3::Y).to_array(), upper(right_high)),
                                ]);
                                for power in 0..4 {
                                    let actual = door_placement::door(
                                        "minecraft:oak_door",
                                        look,
                                        IVec3::ZERO,
                                        DVec3::new(x, 0.5, z),
                                        power != 0,
                                        |offset| neighbors.get(&offset.to_array()),
                                    )
                                    .context("door placement rejected a supported case")?;
                                    let p = &actual.properties;
                                    let actual = [
                                        direction_name(&p["facing"]),
                                        u8::from(p["hinge"] == "right"),
                                        flag(&p["open"]),
                                        flag(&p["powered"]),
                                    ];
                                    let mut java = [0; 4];
                                    expected.read_exact(&mut java)?;
                                    assert_eq!(
                                        actual, java,
                                        "look={look:?} x={x} z={z} left={left} right={right} left_high={left_high} right_high={right_high} power={power}"
                                    );
                                    door_count += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let mut trapdoor_count = 0;
    for look in looks {
        for face in [
            IVec3::NEG_Y,
            IVec3::Y,
            IVec3::NEG_Z,
            IVec3::Z,
            IVec3::NEG_X,
            IVec3::X,
        ] {
            for replace in [false, true] {
                for y in fractions {
                    for fluid in 0..4 {
                        for power in 0..2 {
                            let actual = door_placement::trapdoor(
                                "minecraft:oak_trapdoor",
                                look,
                                face,
                                replace,
                                0,
                                y,
                                fluid == 1,
                                power != 0,
                            )
                            .context("trapdoor placement rejected a supported case")?;
                            let p = &actual.properties;
                            let actual = [
                                direction_name(&p["facing"]),
                                u8::from(p["half"] == "top"),
                                flag(&p["open"]),
                                flag(&p["powered"]),
                                flag(&p["waterlogged"]),
                            ];
                            let mut java = [0; 5];
                            expected.read_exact(&mut java)?;
                            assert_eq!(
                                actual, java,
                                "look={look:?} face={face:?} replace={replace} y={y} fluid={fluid} power={power}"
                            );
                            trapdoor_count += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(expected.position(), expected.get_ref().len() as u64);
    let items = std::fs::read_to_string(items)?;
    let items: Vec<_> = items.lines().collect();
    assert_eq!(items.len(), 44);
    for item in items {
        assert_eq!(
            door_placement::item_kind(item),
            Some(if item.ends_with("_trapdoor") {
                DoorItem::Trapdoor
            } else {
                DoorItem::Door
            }),
            "{item}"
        );
    }
    eprintln!(
        "Compared {door_count} door and {trapdoor_count} trapdoor placement states across 44 built-in items"
    );
    Ok(())
}
