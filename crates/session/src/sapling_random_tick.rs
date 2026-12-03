//! Java 26.3's sapling random-tick decision, before tree placement.

use anyhow::{Context, Result, ensure};
use native_core::random::LegacyRandom;
use native_world::loaded::BlockState;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SaplingTick {
    Unchanged,
    AdvanceStage,
    GrowTree,
}

pub(crate) fn is_sapling(name: &str) -> bool {
    matches!(
        name,
        "minecraft:oak_sapling"
            | "minecraft:spruce_sapling"
            | "minecraft:birch_sapling"
            | "minecraft:jungle_sapling"
            | "minecraft:acacia_sapling"
            | "minecraft:cherry_sapling"
            | "minecraft:dark_oak_sapling"
            | "minecraft:pale_oak_sapling"
            | "minecraft:poplar_sapling"
    )
}

/// These growers have a large-tree candidate but no single-tree candidate,
/// even when flowers are present. The large candidate is selected before
/// checking for a 2x2 square, and its one-entry list still consumes nextInt(1).
pub(crate) fn large_only_grower(name: &str, random: &mut LegacyRandom) -> bool {
    if !matches!(
        name,
        "minecraft:dark_oak_sapling" | "minecraft:pale_oak_sapling"
    ) {
        return false;
    }
    random.next_int_bound(1).expect("positive weight");
    true
}

/// Query each candidate square in Java's X, Z and within-square order. Stage
/// does not matter: Java checks whether the four states have the same block.
pub(crate) fn has_large_sapling_square(
    mut is_same_block: impl FnMut(i32, i32) -> Result<bool>,
) -> Result<bool> {
    for x in [0, -1] {
        for z in [0, -1] {
            let mut same = true;
            for (dx, dz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                same &= is_same_block(x + dx, z + dz)?;
            }
            if same {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Return true only for neighbor states whose Java shape callback is known
/// to leave the world, scheduled ticks, and level RNG unchanged.
pub(crate) fn shape_neighbor_unchanged(
    neighbor: &BlockState,
    below_sapling: bool,
    sapling_is_snow: Option<bool>,
) -> bool {
    match neighbor.name.as_str() {
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air" | "minecraft:stone"
        | "minecraft:dirt" => neighbor.properties.is_empty(),
        "minecraft:grass_block" | "minecraft:podzol" | "minecraft:mycelium"
            if neighbor.properties.len() == 1 =>
        {
            let snowy = match neighbor.properties.get("snowy").map(String::as_str) {
                Some("true") => true,
                Some("false") => false,
                _ => return false,
            };
            !below_sapling || sapling_is_snow == Some(snowy)
        }
        _ => false,
    }
}

/// Read light before drawing from the level RNG. Tree generation is a
/// separate operation because it can consume more randomness and change many
/// blocks, entities, and scheduled updates.
pub(crate) fn random_tick(
    state: &BlockState,
    random: &mut LegacyRandom,
    brightness_above: impl FnOnce() -> Result<u8>,
) -> Result<SaplingTick> {
    ensure!(is_sapling(&state.name), "not a supported sapling");
    let stage = state
        .properties
        .get("stage")
        .context("sapling stage missing")?;
    ensure!(
        state.properties.len() == 1 && matches!(stage.as_str(), "0" | "1"),
        "invalid sapling state"
    );
    let brightness = brightness_above()?;
    ensure!(brightness <= 15, "invalid sapling brightness");
    if brightness < 9 || random.next_int_bound(7) != Some(0) {
        return Ok(SaplingTick::Unchanged);
    }
    Ok(if stage == "0" {
        SaplingTick::AdvanceStage
    } else {
        SaplingTick::GrowTree
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sapling(stage: &str) -> BlockState {
        BlockState {
            name: "minecraft:oak_sapling".into(),
            properties: BTreeMap::from([("stage".into(), stage.into())]),
        }
    }

    #[test]
    fn unavailable_light_and_invalid_state_do_not_consume_rng() {
        for stage in ["0", "1", "invalid"] {
            let mut random = LegacyRandom::new(123);
            assert!(
                random_tick(&sapling(stage), &mut random, || {
                    anyhow::bail!("light unavailable")
                })
                .is_err()
            );
            assert_eq!(random.next_int(), LegacyRandom::new(123).next_int());
        }
    }

    #[test]
    fn unsupported_or_unknown_neighbor_effects_are_not_certified() {
        let water = BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        };
        let grass = BlockState {
            name: "minecraft:grass_block".into(),
            properties: BTreeMap::from([("snowy".into(), "false".into())]),
        };
        assert!(!shape_neighbor_unchanged(&water, false, Some(false)));
        assert!(!shape_neighbor_unchanged(&grass, true, None));
        assert!(!shape_neighbor_unchanged(&grass, true, Some(true)));
        assert!(shape_neighbor_unchanged(&grass, true, Some(false)));
        assert!(shape_neighbor_unchanged(&grass, false, None));
    }

    #[test]
    fn large_tree_square_checks_order_and_propagates_missing_cells() {
        let mut visited = Vec::new();
        assert!(
            !has_large_sapling_square(|x, z| {
                visited.push((x, z));
                Ok(x == 0 && z == 0)
            })
            .unwrap()
        );
        assert_eq!(
            visited,
            [
                (0, 0),
                (1, 0),
                (0, 1),
                (1, 1),
                (0, -1),
                (1, -1),
                (0, 0),
                (1, 0),
                (-1, 0),
                (0, 0),
                (-1, 1),
                (0, 1),
                (-1, -1),
                (0, -1),
                (-1, 0),
                (0, 0),
            ]
        );
        assert!(
            has_large_sapling_square(|x, z| {
                if (x, z) == (1, 1) {
                    anyhow::bail!("missing chunk")
                }
                Ok(true)
            })
            .is_err()
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn sapling_decisions_match_java() -> Result<()> {
        use std::{cell::Cell, path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
        let temp = tempfile::tempdir()?;
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"]
            .as_array()
            .context("libraries missing")?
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
        let source = temp.path().join("SaplingRandomTickOracle.java");
        let shape_source = temp.path().join("SaplingShapeOracle.java");
        let grower_source = temp.path().join("LargeSaplingGrowerOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/SaplingRandomTickOracle.java"),
        )?;
        std::fs::write(
            &shape_source,
            include_str!("../tests/java/SaplingShapeOracle.java"),
        )?;
        std::fs::write(
            &grower_source,
            include_str!("../tests/java/LargeSaplingGrowerOracle.java"),
        )?;
        let compile = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(source)
            .arg(shape_source)
            .arg(grower_source)
            .output()?;
        ensure!(
            compile.status.success(),
            "Java compilation: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("SaplingRandomTickOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "Java oracle: {}\n{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        let stdout = std::str::from_utf8(&output.stdout)?;
        let mut count = 0;
        let mut actions = [0_usize; 3];
        for line in stdout.lines().filter_map(|line| line.strip_prefix("S ")) {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(fields.len() == 7, "bad Java result: {line}");
            let state = BlockState {
                name: fields[0].into(),
                properties: BTreeMap::from([("stage".into(), fields[1].into())]),
            };
            let light: u8 = fields[2].parse()?;
            let seed: i64 = fields[3].parse()?;
            let expected = match fields[4] {
                "none" => SaplingTick::Unchanged,
                "advance" => SaplingTick::AdvanceStage,
                "grow" => SaplingTick::GrowTree,
                _ => anyhow::bail!("bad Java action: {line}"),
            };
            let reads = Cell::new(0);
            let mut random = LegacyRandom::new(seed);
            let actual = random_tick(&state, &mut random, || {
                reads.set(reads.get() + 1);
                Ok(light)
            })?;
            assert_eq!(actual, expected, "{line}");
            assert_eq!(reads.get(), fields[5].parse::<u32>()?, "{line}");
            assert_eq!(random.next_int(), fields[6].parse::<i32>()?, "{line}");
            actions[match actual {
                SaplingTick::Unchanged => 0,
                SaplingTick::AdvanceStage => 1,
                SaplingTick::GrowTree => 2,
            }] += 1;
            count += 1;
        }
        assert_eq!(count, 9 * 2 * 4 * 128);
        assert!(actions.into_iter().all(|count| count > 0));

        let shapes = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("SaplingShapeOracle")
            .output()?;
        ensure!(
            shapes.status.success(),
            "Java shape oracle: {}",
            String::from_utf8_lossy(&shapes.stderr)
        );
        let stdout = std::str::from_utf8(&shapes.stdout)?;
        let mut count = 0;
        for line in stdout.lines().filter_map(|line| line.strip_prefix("N ")) {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(fields.len() == 6, "bad Java neighbor result: {line}");
            let properties = if fields[1] == "none" {
                BTreeMap::new()
            } else {
                BTreeMap::from([("snowy".into(), fields[1].into())])
            };
            let state = BlockState {
                name: fields[0].into(),
                properties,
            };
            let below = fields[2] == "down";
            let snow_tag = fields[3].parse::<bool>()?;
            let unchanged = fields[4].parse::<bool>()?;
            assert_eq!(
                shape_neighbor_unchanged(&state, below, Some(snow_tag)),
                unchanged,
                "{line}"
            );
            assert_eq!(
                LegacyRandom::new(-17).next_int(),
                fields[5].parse::<i32>()?,
                "{line}"
            );
            count += 1;
        }
        assert_eq!(count, 11 * 6 * 2);

        let growers = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("LargeSaplingGrowerOracle")
            .output()?;
        ensure!(
            growers.status.success(),
            "Java grower oracle: {}\n{}",
            String::from_utf8_lossy(&growers.stderr),
            String::from_utf8_lossy(&growers.stdout)
        );
        let offsets = [
            (-1, -1),
            (-1, 0),
            (-1, 1),
            (0, -1),
            (0, 1),
            (1, -1),
            (1, 0),
            (1, 1),
        ];
        let mut count = 0;
        let mut results = [0, 0];
        for line in std::str::from_utf8(&growers.stdout)?
            .lines()
            .filter_map(|line| line.strip_prefix("M "))
        {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(fields.len() == 6, "bad Java grower result: {line}");
            let name = match fields[0] {
                "0" => "minecraft:dark_oak_sapling",
                "1" => "minecraft:pale_oak_sapling",
                _ => anyhow::bail!("unknown Java sapling: {line}"),
            };
            let mask: u8 = fields[1].parse()?;
            let seed: i64 = fields[3].parse()?;
            let expected: bool = fields[4].parse()?;
            let mut random = LegacyRandom::new(seed);
            assert!(large_only_grower(name, &mut random));
            let actual = has_large_sapling_square(|x, z| {
                Ok((x == 0 && z == 0)
                    || offsets
                        .iter()
                        .position(|p| *p == (x, z))
                        .is_some_and(|bit| mask & (1 << bit) != 0))
            })?;
            assert_eq!(actual, expected, "{line}");
            assert_eq!(random.next_int(), fields[5].parse::<i32>()?, "{line}");
            results[usize::from(actual)] += 1;
            count += 1;
        }
        assert_eq!(count, 2 * 256 * 2 * 4);
        assert!(results.into_iter().all(|count| count > 0));
        Ok(())
    }
}
