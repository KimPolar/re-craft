//! Hand interactions for the verified 26.3 door and trapdoor states.

use native_world::{collision, loaded::BlockState};

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct DoorUse {
    pub state: BlockState,
    pub opening: bool,
    pub waterlogged: bool,
    pub sound: &'static str,
}

/// Iron doors pass the interaction to the held item. Unsupported or malformed
/// block states also return `None`; callers must not infer their behavior.
pub(crate) fn hand_use(state: &BlockState) -> Option<DoorUse> {
    let (opening, waterlogged, suffix) =
        if let Some((open, waterlogged)) = collision::trapdoor_state(state) {
            (!open, waterlogged, "_trapdoor")
        } else {
            (!collision::door_open(state)?, false, "_door")
        };
    let family = state
        .name
        .strip_prefix("minecraft:")?
        .strip_suffix(suffix)?;
    if family == "iron" {
        return None;
    }
    let sound = sound(state, opening)?;
    let mut next = state.clone();
    next.properties.insert("open".into(), opening.to_string());
    Some(DoorUse {
        state: next,
        opening,
        waterlogged,
        sound,
    })
}

/// The same block-set sounds are used by hand and redstone activation.
pub(crate) fn sound(state: &BlockState, opening: bool) -> Option<&'static str> {
    let (suffix, trapdoor) = if collision::trapdoor_state(state).is_some() {
        ("_trapdoor", true)
    } else if collision::door_open(state).is_some() {
        ("_door", false)
    } else {
        return None;
    };
    let family = state
        .name
        .strip_prefix("minecraft:")?
        .strip_suffix(suffix)?;
    let sounds = match family {
        "iron" => [
            "minecraft:block.iron_door.open",
            "minecraft:block.iron_door.close",
            "minecraft:block.iron_trapdoor.open",
            "minecraft:block.iron_trapdoor.close",
        ],
        "bamboo" => [
            "minecraft:block.bamboo_wood_door.open",
            "minecraft:block.bamboo_wood_door.close",
            "minecraft:block.bamboo_wood_trapdoor.open",
            "minecraft:block.bamboo_wood_trapdoor.close",
        ],
        "cherry" => [
            "minecraft:block.cherry_wood_door.open",
            "minecraft:block.cherry_wood_door.close",
            "minecraft:block.cherry_wood_trapdoor.open",
            "minecraft:block.cherry_wood_trapdoor.close",
        ],
        "crimson" | "warped" => [
            "minecraft:block.nether_wood_door.open",
            "minecraft:block.nether_wood_door.close",
            "minecraft:block.nether_wood_trapdoor.open",
            "minecraft:block.nether_wood_trapdoor.close",
        ],
        "copper"
        | "exposed_copper"
        | "weathered_copper"
        | "oxidized_copper"
        | "waxed_copper"
        | "waxed_exposed_copper"
        | "waxed_weathered_copper"
        | "waxed_oxidized_copper" => [
            "minecraft:block.copper_door.open",
            "minecraft:block.copper_door.close",
            "minecraft:block.copper_trapdoor.open",
            "minecraft:block.copper_trapdoor.close",
        ],
        _ => [
            "minecraft:block.wooden_door.open",
            "minecraft:block.wooden_door.close",
            "minecraft:block.wooden_trapdoor.open",
            "minecraft:block.wooden_trapdoor.close",
        ],
    };
    Some(sounds[usize::from(trapdoor) * 2 + usize::from(!opening)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn block(name: &str, trapdoor: bool) -> BlockState {
        let mut properties = BTreeMap::from([
            ("facing".into(), "north".into()),
            ("open".into(), "false".into()),
            ("powered".into(), "true".into()),
        ]);
        if trapdoor {
            properties.insert("half".into(), "bottom".into());
            properties.insert("waterlogged".into(), "true".into());
        } else {
            properties.insert("half".into(), "lower".into());
            properties.insert("hinge".into(), "left".into());
        }
        BlockState {
            name: name.into(),
            properties,
        }
    }

    #[test]
    fn hand_use_preserves_properties_and_iron_passes() {
        for trapdoor in [false, true] {
            let suffix = if trapdoor { "trapdoor" } else { "door" };
            let old = block(&format!("minecraft:oak_{suffix}"), trapdoor);
            let action = hand_use(&old).unwrap();
            assert!(action.opening);
            assert_eq!(action.waterlogged, trapdoor);
            assert_eq!(action.state.properties["powered"], "true");
            assert_eq!(action.state.properties["open"], "true");
            assert_eq!(hand_use(&action.state).unwrap().state, old);
            assert!(hand_use(&block(&format!("minecraft:iron_{suffix}"), trapdoor)).is_none());
        }
        let mut invalid = block("minecraft:oak_door", false);
        invalid.properties.insert("half".into(), "invalid".into());
        assert!(hand_use(&invalid).is_none());
        invalid.name = "example:oak_door".into();
        assert!(hand_use(&invalid).is_none());
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn all_door_and_trapdoor_hand_interactions_match_java() -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let _verified = native_resources::packs::ResourceStack::open(&game)?;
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
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
                )
            })
            .join("bin");
        let source = temp.path().join("DoorUseOracle.java");
        let output = temp.path().join("doors.json");
        std::fs::write(&source, include_str!("../tests/java/DoorUseOracle.java"))?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let result = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("DoorUseOracle")
            .arg(&output)
            .output()?;
        ensure!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(output)?)?;
        ensure!(rows.len() == 2_816, "unexpected Java door registry size");
        for row in rows {
            let state = BlockState {
                name: row["id"].as_str().context("missing block id")?.to_owned(),
                properties: serde_json::from_value(row["before"].clone())?,
            };
            let action = hand_use(&state);
            assert_eq!(
                action.is_some(),
                row["success"].as_bool().unwrap(),
                "{state:?}"
            );
            let mut random = native_core::random::LegacyRandom::new(42);
            if let Some(action) = action {
                assert_eq!(
                    serde_json::to_value(&action.state.properties)?,
                    row["after"],
                    "{state:?}"
                );
                assert_eq!(action.sound, row["sound"].as_str().unwrap(), "{state:?}");
                assert_eq!(row["category"], "BLOCKS", "{state:?}");
                assert_eq!(row["volume"].as_f64(), Some(1.0), "{state:?}");
                assert_eq!(
                    (random.next_float() * 0.1 + 0.9).to_bits(),
                    (row["pitch"].as_f64().unwrap() as f32).to_bits(),
                    "{state:?}"
                );
                assert_eq!(
                    row["event"],
                    if action.opening {
                        "block_open"
                    } else {
                        "block_close"
                    },
                    "{state:?}"
                );
                assert_eq!(
                    row["water_delay"].as_i64().unwrap(),
                    if action.waterlogged { 5 } else { -1 },
                    "{state:?}"
                );
                assert_eq!(
                    row["flags"].as_i64().unwrap(),
                    if state.name.ends_with("_trapdoor") {
                        2
                    } else {
                        10
                    },
                    "{state:?}"
                );
            }
            assert_eq!(
                i64::from(random.next_int()),
                row["next_random"].as_i64().unwrap(),
                "{state:?}"
            );
        }
        Ok(())
    }
}
