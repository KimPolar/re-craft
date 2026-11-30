//! Java 26.3 sulfur-spike random ticks and growth.

use anyhow::{Result, ensure};
use glam::IVec3;
use native_core::random::LegacyRandom;
use native_world::fluid::{FluidKind, FluidState};
use native_world::loaded::BlockState;

const GROWTH_PROBABILITY: f32 = 0.011_377_778;

pub(crate) trait SulfurWorld {
    fn spike_is_tagged(&mut self) -> Result<bool>;
    fn sulfur_above(&mut self, position: IVec3) -> Result<bool>;
    fn block(&mut self, position: IVec3) -> Result<BlockState>;
    fn is_speleothem(&mut self, state: &BlockState) -> Result<bool>;
    fn sturdy_top(&mut self, state: &BlockState) -> Result<bool>;
    fn water_tagged(&mut self, state: &BlockState) -> Result<bool>;
    fn set_speleothem(
        &mut self,
        position: IVec3,
        state: BlockState,
        random: &mut LegacyRandom,
    ) -> Result<()>;
}

/// `isTip` checks the active tag before reading the thickness property.
fn is_tip(world: &mut impl SulfurWorld, state: &BlockState) -> Result<bool> {
    if !world.is_speleothem(state)? {
        return Ok(false);
    }
    let thickness = state
        .properties
        .get("thickness")
        .ok_or_else(|| anyhow::anyhow!("tagged speleothem has no thickness"))?;
    ensure!(
        matches!(
            thickness.as_str(),
            "tip" | "tip_merge" | "frustum" | "middle" | "base"
        ),
        "invalid tagged speleothem thickness"
    );
    Ok(thickness == "tip")
}

fn tip_direction_and_wet(state: &BlockState) -> Result<(&str, bool)> {
    let direction = state
        .properties
        .get("vertical_direction")
        .map(String::as_str)
        .ok_or_else(|| anyhow::anyhow!("speleothem tip has no direction"))?;
    ensure!(
        matches!(direction, "up" | "down"),
        "invalid speleothem tip direction"
    );
    let wet = match state.properties.get("waterlogged").map(String::as_str) {
        Some("true") => true,
        Some("false") => false,
        _ => anyhow::bail!("invalid speleothem tip waterlogged state"),
    };
    Ok((direction, wet))
}

fn offset_y(position: IVec3, offset: i32) -> Result<IVec3> {
    Ok(IVec3::new(
        position.x,
        position
            .y
            .checked_add(offset)
            .ok_or_else(|| anyhow::anyhow!("sulfur spike position overflow"))?,
        position.z,
    ))
}

fn fluid(state: &BlockState) -> Result<Option<FluidState>> {
    if let Some(wet) = state.properties.get("waterlogged") {
        ensure!(
            matches!(wet.as_str(), "true" | "false"),
            "invalid waterlogged state"
        );
    }
    FluidState::from_block(state).map_err(anyhow::Error::msg)
}

fn air(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    )
}

fn opposite_tip(world: &mut impl SulfurWorld, state: &BlockState, direction: &str) -> Result<bool> {
    if !is_tip(world, state)? {
        return Ok(false);
    }
    let (facing, _) = tip_direction_and_wet(state)?;
    Ok(facing == direction && state.name == "minecraft:sulfur_spike")
}

fn can_tip_grow(world: &mut impl SulfurWorld, tip: IVec3, direction: i32) -> Result<bool> {
    let target = world.block(offset_y(tip, direction)?)?;
    if fluid(&target)?.is_some() {
        return Ok(false);
    }
    if air(&target) {
        return Ok(true);
    }
    opposite_tip(world, &target, if direction < 0 { "up" } else { "down" })
}

/// Sulfur spikes have a maximum growing length of two; `findTip` checks the
/// starting state and, when necessary, exactly one block below it.
fn growth_tip(
    world: &mut impl SulfurWorld,
    state: &BlockState,
    position: IVec3,
) -> Result<Option<IVec3>> {
    let (tip, tip_position) = if state.properties["thickness"] == "tip" {
        (state.clone(), position)
    } else {
        let tip_position = offset_y(position, -1)?;
        let below = world.block(tip_position)?;
        if !is_tip(world, &below)? {
            return Ok(None);
        }
        (below, tip_position)
    };
    let (direction, wet) = tip_direction_and_wet(&tip)?;
    if direction != "down" || wet {
        return Ok(None);
    }
    if can_tip_grow(world, tip_position, -1)? {
        Ok(Some(tip_position))
    } else {
        Ok(None)
    }
}

fn place(
    world: &mut impl SulfurWorld,
    position: IVec3,
    direction: &str,
    thickness: &str,
    random: &mut LegacyRandom,
) -> Result<()> {
    let original = world.block(position)?;
    let wet = fluid(&original)?.is_some_and(|fluid| fluid.kind == FluidKind::Water && fluid.source);
    world.set_speleothem(
        position,
        BlockState {
            name: "minecraft:sulfur_spike".into(),
            properties: std::collections::BTreeMap::from([
                ("vertical_direction".into(), direction.into()),
                ("thickness".into(), thickness.into()),
                ("waterlogged".into(), wet.to_string()),
            ]),
        },
        random,
    )
}

fn grow(
    world: &mut impl SulfurWorld,
    start: IVec3,
    direction: i32,
    random: &mut LegacyRandom,
) -> Result<()> {
    let target_pos = offset_y(start, direction)?;
    let target = world.block(target_pos)?;
    if opposite_tip(world, &target, if direction < 0 { "up" } else { "down" })? {
        let (upper, lower) = if direction < 0 {
            (start, target_pos)
        } else {
            (target_pos, start)
        };
        place(world, upper, "down", "tip_merge", random)?;
        place(world, lower, "up", "tip_merge", random)?;
    } else if air(&target) || target.name == "minecraft:water" {
        place(
            world,
            target_pos,
            if direction < 0 { "down" } else { "up" },
            "tip",
            random,
        )?;
    }
    Ok(())
}

fn grow_stalagmite(
    world: &mut impl SulfurWorld,
    tip: IVec3,
    random: &mut LegacyRandom,
) -> Result<()> {
    let mut current = tip;
    for _ in 0..10 {
        current = offset_y(current, -1)?;
        let state = world.block(current)?;
        if fluid(&state)?.is_some() {
            return Ok(());
        }
        if opposite_tip(world, &state, "up")? && can_tip_grow(world, current, 1)? {
            return grow(world, current, 1, random);
        }
        let support_pos = offset_y(current, -1)?;
        let support = world.block(support_pos)?;
        let sturdy = world.sturdy_top(&support)?;
        let same_up = if sturdy || !world.is_speleothem(&support)? {
            false
        } else {
            let direction = support
                .properties
                .get("vertical_direction")
                .ok_or_else(|| anyhow::anyhow!("tagged speleothem has no direction"))?;
            ensure!(
                matches!(direction.as_str(), "up" | "down"),
                "invalid speleothem direction"
            );
            direction == "up" && support.name == "minecraft:sulfur_spike"
        };
        if (sturdy || same_up) && !world.water_tagged(&support)? {
            return grow(world, support_pos, 1, random);
        }
    }
    Ok(())
}

pub(crate) fn random_tick(
    world: &mut impl SulfurWorld,
    state: &BlockState,
    position: IVec3,
    random: &mut LegacyRandom,
) -> Result<()> {
    ensure!(
        state.name == "minecraft:sulfur_spike"
            && state.properties.len() == 3
            && matches!(
                state.properties.get("waterlogged").map(String::as_str),
                Some("true" | "false")
            )
            && matches!(
                state
                    .properties
                    .get("vertical_direction")
                    .map(String::as_str),
                Some("up" | "down")
            )
            && matches!(
                state.properties.get("thickness").map(String::as_str),
                Some("tip" | "tip_merge" | "frustum" | "middle" | "base")
            ),
        "invalid sulfur spike state"
    );
    if random.next_float() >= GROWTH_PROBABILITY
        || state.properties["vertical_direction"] == "up"
        || !world.spike_is_tagged()?
        || !world.sulfur_above(position)?
    {
        return Ok(());
    }
    if let Some(tip) = growth_tip(world, state, position)? {
        if random.next_bool() {
            grow(world, tip, -1, random)?;
        } else {
            grow_stalagmite(world, tip, random)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use super::*;

    struct World {
        tagged: Option<bool>,
        sulfur: Option<bool>,
        blocks: HashMap<IVec3, BlockState>,
        tagged_other: bool,
        missing_below: bool,
    }

    impl World {
        fn new(tagged: Option<bool>, sulfur: Option<bool>) -> Self {
            Self {
                tagged,
                sulfur,
                blocks: HashMap::new(),
                tagged_other: false,
                missing_below: false,
            }
        }
    }

    impl SulfurWorld for World {
        fn spike_is_tagged(&mut self) -> Result<bool> {
            self.tagged
                .ok_or_else(|| anyhow::anyhow!("tag unavailable"))
        }
        fn sulfur_above(&mut self, _: IVec3) -> Result<bool> {
            self.sulfur
                .ok_or_else(|| anyhow::anyhow!("support unavailable"))
        }
        fn block(&mut self, position: IVec3) -> Result<BlockState> {
            ensure!(!self.missing_below, "neighbor unavailable");
            Ok(self
                .blocks
                .get(&position)
                .cloned()
                .unwrap_or_else(|| BlockState {
                    name: "minecraft:air".into(),
                    properties: BTreeMap::new(),
                }))
        }
        fn is_speleothem(&mut self, state: &BlockState) -> Result<bool> {
            if state.name == "minecraft:sulfur_spike" {
                self.spike_is_tagged()
            } else {
                Ok(self.tagged_other && state.name == "minecraft:pointed_dripstone")
            }
        }
        fn sturdy_top(&mut self, state: &BlockState) -> Result<bool> {
            Ok(matches!(
                state.name.as_str(),
                "minecraft:stone" | "minecraft:sulfur"
            ))
        }
        fn water_tagged(&mut self, state: &BlockState) -> Result<bool> {
            Ok(fluid(state)?.is_some_and(|fluid| fluid.kind == FluidKind::Water))
        }
        fn set_speleothem(&mut self, _: IVec3, _: BlockState, _: &mut LegacyRandom) -> Result<()> {
            anyhow::bail!("test world does not permit growth")
        }
    }

    fn spike(direction: &str, thickness: &str, wet: bool) -> BlockState {
        BlockState {
            name: "minecraft:sulfur_spike".into(),
            properties: BTreeMap::from([
                ("vertical_direction".into(), direction.into()),
                ("thickness".into(), thickness.into()),
                ("waterlogged".into(), wet.to_string()),
            ]),
        }
    }

    #[test]
    fn random_tick_only_queries_needed_data_and_rejects_possible_growth() {
        let seed = (0..100_000_i64)
            .find(|seed| {
                let mut random = LegacyRandom::new(*seed * 1_000_003);
                random.next_float() < GROWTH_PROBABILITY && random.next_bool()
            })
            .unwrap()
            * 1_000_003;
        for (direction, tagged, sulfur, succeeds) in [
            ("up", None, None, true),
            ("down", Some(false), None, true),
            ("down", Some(true), Some(false), true),
            ("down", Some(true), Some(true), false),
            ("down", None, None, false),
            ("down", Some(true), None, false),
        ] {
            let mut random = LegacyRandom::new(seed);
            let mut expected = random.clone();
            expected.next_float();
            if direction == "down" && tagged == Some(true) && sulfur == Some(true) {
                expected.next_bool();
            }
            let result = random_tick(
                &mut World::new(tagged, sulfur),
                &spike(direction, "tip", false),
                IVec3::ZERO,
                &mut random,
            );
            assert_eq!(
                result.is_ok(),
                succeeds,
                "{direction} {tagged:?} {sulfur:?}"
            );
            assert_eq!(random.next_int(), expected.next_int());
        }
        let mut invalid = spike("down", "tip", false);
        invalid
            .properties
            .insert("waterlogged".into(), "invalid".into());
        assert!(
            random_tick(
                &mut World::new(None, None),
                &invalid,
                IVec3::ZERO,
                &mut LegacyRandom::new(seed),
            )
            .is_err()
        );
    }

    #[test]
    fn blocked_growth_preserves_random_and_possible_growth_remains_rejected() {
        let seed = (0..100_000_i64)
            .map(|value| value * 1_000_003)
            .find(|seed| {
                let mut random = LegacyRandom::new(*seed);
                random.next_float() < GROWTH_PROBABILITY && random.next_bool()
            })
            .unwrap();
        let solid = BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        };
        let water = BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::new(),
        };
        let mut pointed = spike("down", "tip", false);
        pointed.name = "minecraft:pointed_dripstone".into();
        for (root, below, second, expected) in [
            (spike("down", "tip", true), None, None, true),
            (spike("down", "tip", false), Some(solid.clone()), None, true),
            (spike("down", "tip", false), Some(water), None, true),
            (
                spike("down", "base", false),
                Some(solid.clone()),
                None,
                true,
            ),
            (
                spike("down", "base", false),
                Some(spike("up", "tip", false)),
                None,
                true,
            ),
            (
                spike("down", "base", false),
                Some(pointed.clone()),
                Some(solid.clone()),
                true,
            ),
            (spike("down", "base", false), Some(pointed), None, false),
            (spike("down", "tip", false), None, None, false),
            (
                spike("down", "tip", false),
                Some(spike("up", "tip", false)),
                None,
                false,
            ),
        ] {
            let mut world = World::new(Some(true), Some(true));
            world.tagged_other = true;
            if let Some(state) = below {
                world.blocks.insert(IVec3::NEG_Y, state);
            }
            if let Some(state) = second {
                world.blocks.insert(IVec3::NEG_Y * 2, state);
            }
            let mut random = LegacyRandom::new(seed);
            let mut expected_random = random.clone();
            expected_random.next_float();
            if !expected {
                expected_random.next_bool();
            }
            assert_eq!(
                random_tick(&mut world, &root, IVec3::ZERO, &mut random).is_ok(),
                expected
            );
            assert_eq!(random.next_int(), expected_random.next_int());
        }

        let mut missing = World::new(Some(true), Some(true));
        missing.missing_below = true;
        assert!(
            random_tick(
                &mut missing,
                &spike("down", "tip", false),
                IVec3::ZERO,
                &mut LegacyRandom::new(seed),
            )
            .is_err()
        );
        assert!(
            random_tick(
                &mut missing,
                &spike("down", "tip", true),
                IVec3::ZERO,
                &mut LegacyRandom::new(seed),
            )
            .is_ok()
        );

        let mut untagged = World::new(Some(true), Some(true));
        let mut pointed = spike("down", "tip", false);
        pointed.name = "minecraft:pointed_dripstone".into();
        untagged.blocks.insert(IVec3::NEG_Y, pointed);
        let root = spike("down", "base", false);
        assert!(
            random_tick(
                &mut untagged,
                &root,
                IVec3::ZERO,
                &mut LegacyRandom::new(seed)
            )
            .is_ok()
        );
        untagged.tagged_other = true;
        assert!(
            random_tick(
                &mut untagged,
                &root,
                IVec3::ZERO,
                &mut LegacyRandom::new(seed)
            )
            .is_err()
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn blocked_growth_matches_java_26_3() -> Result<()> {
        use anyhow::{Context, ensure};
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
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
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"
            )).join("bin");
        let source = temp.path().join("SulfurSpikeBlockedGrowthOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/SulfurSpikeBlockedGrowthOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let checked = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(classpath)
            .arg("SulfurSpikeBlockedGrowthOracle")
            .output()?;
        ensure!(
            checked.status.success(),
            "Java execution failed: {} {}",
            String::from_utf8_lossy(&checked.stdout),
            String::from_utf8_lossy(&checked.stderr)
        );

        let plain = |name: &str| BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        };
        let mut candidates = vec![plain("air"), plain("stone"), plain("water"), plain("lava")];
        candidates.extend([
            spike("up", "tip", false),
            spike("up", "tip", true),
            spike("down", "tip", false),
            spike("down", "tip", true),
            spike("down", "middle", false),
        ]);
        for (direction, wet) in [("up", false), ("down", false), ("down", true)] {
            let mut pointed = spike(direction, "tip", wet);
            pointed.name = "minecraft:pointed_dripstone".into();
            candidates.push(pointed);
        }
        let stdout = String::from_utf8(checked.stdout)?;
        let mut cases = 0;
        for line in stdout.lines().filter(|line| line.starts_with("TICK\t")) {
            let fields: Vec<_> = line.split('\t').collect();
            ensure!(fields.len() == 8, "invalid oracle row");
            let mut world = World::new(Some(true), Some(true));
            world.tagged_other = fields[4].parse()?;
            world.blocks.insert(
                IVec3::NEG_Y,
                candidates[fields[3].parse::<usize>()?].clone(),
            );
            world.blocks.insert(
                IVec3::NEG_Y * 2,
                plain(if fields[5].parse()? { "air" } else { "stone" }),
            );
            let root = spike("down", fields[1], fields[2].parse()?);
            let mut random = LegacyRandom::new(fields[6].parse()?);
            random_tick(&mut world, &root, IVec3::ZERO, &mut random)?;
            assert_eq!(random.next_int(), fields[7].parse::<i32>()?, "{line}");
            cases += 1;
        }
        assert!(cases > 10_000, "only {cases} Java cases");
        eprintln!("Compared {cases} blocked sulfur-spike growth ticks with Java 26.3");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn no_growth_branches_match_java_26_3() -> Result<()> {
        use anyhow::{Context, ensure};
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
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
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"
            )).join("bin");
        let source = temp.path().join("SulfurSpikeRandomOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/SulfurSpikeRandomOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let checked = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(classpath)
            .arg("SulfurSpikeRandomOracle")
            .output()?;
        ensure!(
            checked.status.success(),
            "Java execution failed: {}",
            String::from_utf8_lossy(&checked.stderr)
        );
        let stdout = String::from_utf8(checked.stdout)?;
        let mut cases = 0;
        for line in stdout.lines().filter(|line| line.starts_with("TICK\t")) {
            let fields: Vec<_> = line.split('\t').collect();
            ensure!(fields.len() == 8, "invalid oracle row");
            let seed: i64 = fields[1].parse()?;
            let wet: bool = fields[4].parse()?;
            let tagged: bool = fields[5].parse()?;
            let support: u8 = fields[6].parse()?;
            let expected: i32 = fields[7].parse()?;
            let mut random = LegacyRandom::new(seed);
            random_tick(
                &mut World::new(Some(tagged), Some(support == 3)),
                &spike(fields[2], fields[3], wet),
                IVec3::ZERO,
                &mut random,
            )?;
            assert_eq!(random.next_int(), expected, "{line}");
            cases += 1;
        }
        assert!(cases > 20_000, "only {cases} Java cases");
        eprintln!("Compared {cases} sulfur-spike no-growth ticks with Java 26.3");
        Ok(())
    }
}
