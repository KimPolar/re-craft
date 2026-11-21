//! Sugar cane random growth and its data-pack-defined support conditions.

use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use glam::IVec3;
use native_resources::{
    ore_feature::OreBlockTags,
    packs::{ResourceId, ResourceProvider},
};
use native_world::{
    fluid::{FluidKind, FluidState},
    loaded::BlockState,
};

pub struct SugarCaneSupportTags {
    blocks: OreBlockTags,
    fluids: BTreeSet<String>,
}

impl SugarCaneSupportTags {
    pub fn load(provider: &mut impl ResourceProvider, registry: &BTreeSet<String>) -> Result<Self> {
        let tags = [
            "minecraft:supports_sugar_cane",
            "minecraft:supports_sugar_cane_adjacently",
            "minecraft:supports_vegetation",
        ]
        .into_iter()
        .map(ResourceId::parse)
        .collect::<Result<BTreeSet<_>>>()?;
        Ok(Self {
            blocks: OreBlockTags::load(provider, registry, &tags)?,
            fluids: native_resources::fluid_tags::load_sugar_cane_adjacent(provider)?,
        })
    }

    pub(crate) fn supports(&self, state: &BlockState) -> Result<bool> {
        self.blocks.contains(
            &ResourceId::parse("minecraft:supports_sugar_cane")?,
            &state.name,
        )
    }

    pub(crate) fn supports_vegetation(&self, state: &BlockState) -> Result<bool> {
        self.blocks.contains(
            &ResourceId::parse("minecraft:supports_vegetation")?,
            &state.name,
        )
    }

    pub(crate) fn adjacent(&self, state: &BlockState) -> Result<bool> {
        let block_matches = self.blocks.contains(
            &ResourceId::parse("minecraft:supports_sugar_cane_adjacently")?,
            &state.name,
        )?;
        if let Some(value) = state.properties.get("waterlogged") {
            ensure!(
                matches!(value.as_str(), "true" | "false"),
                "invalid waterlogged state"
            );
        }
        if matches!(state.name.as_str(), "minecraft:water" | "minecraft:lava") {
            let value = state
                .properties
                .get("level")
                .context("fluid level is missing")?;
            let level = value.parse::<u8>().context("invalid fluid level")?;
            ensure!(
                state.properties.len() == 1 && level <= 15 && *value == level.to_string(),
                "invalid fluid state"
            );
        }
        let fluid = FluidState::from_block(state).map_err(anyhow::Error::msg)?;
        let fluid_id = match fluid {
            None => "minecraft:empty",
            Some(FluidState {
                kind: FluidKind::Water,
                source: true,
                ..
            }) => "minecraft:water",
            Some(FluidState {
                kind: FluidKind::Water,
                source: false,
                ..
            }) => "minecraft:flowing_water",
            Some(FluidState {
                kind: FluidKind::Lava,
                source: true,
                ..
            }) => "minecraft:lava",
            Some(FluidState {
                kind: FluidKind::Lava,
                source: false,
                ..
            }) => "minecraft:flowing_lava",
        };
        if self.fluids.contains(fluid_id) {
            return Ok(true);
        }
        Ok(block_matches)
    }
}

pub(crate) fn age(state: &BlockState) -> Option<u8> {
    if state.name != "minecraft:sugar_cane" || state.properties.len() != 1 {
        return None;
    }
    let value = state.properties.get("age")?;
    let age = value.parse::<u8>().ok()?;
    (age <= 15 && *value == age.to_string()).then_some(age)
}

pub(crate) fn state(age: u8) -> BlockState {
    BlockState {
        name: "minecraft:sugar_cane".into(),
        properties: [("age".into(), age.to_string())].into_iter().collect(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Growth {
    None,
    Age(u8),
    Grow(IVec3),
}

/// Read in the order used by Java's random tick. This decision consumes no
/// random values; callers must separately apply both writes and shape effects.
pub(crate) fn random_tick(
    current: &BlockState,
    position: IVec3,
    mut read: impl FnMut(IVec3) -> Result<BlockState>,
) -> Result<Growth> {
    let age = age(current).context("invalid sugar cane state")?;
    let above = IVec3::new(
        position.x,
        position
            .y
            .checked_add(1)
            .context("sugar cane position overflow")?,
        position.z,
    );
    let upper = read(above)?;
    let is_air = matches!(
        upper.name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    );
    if !is_air {
        return Ok(Growth::None);
    }
    ensure!(
        upper.properties.is_empty(),
        "invalid air state above sugar cane"
    );
    let mut height = 1_i32;
    loop {
        let below = IVec3::new(
            position.x,
            position
                .y
                .checked_sub(height)
                .context("sugar cane position overflow")?,
            position.z,
        );
        if read(below)?.name != "minecraft:sugar_cane" {
            break;
        }
        height = height
            .checked_add(1)
            .context("sugar cane height overflow")?;
    }
    if height >= 3 {
        Ok(Growth::None)
    } else if age == 15 {
        Ok(Growth::Grow(above))
    } else {
        Ok(Growth::Age(age + 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(name: &str) -> BlockState {
        BlockState {
            name: format!("minecraft:{name}"),
            properties: Default::default(),
        }
    }

    #[test]
    fn blocked_and_three_high_columns_do_not_change() -> Result<()> {
        let mut reads = Vec::new();
        let result = random_tick(&state(15), IVec3::ZERO, |position| {
            reads.push(position.y);
            Ok(if position.y == 1 {
                block("stone")
            } else {
                state(0)
            })
        })?;
        assert_eq!(result, Growth::None);
        assert_eq!(reads, [1]);

        reads.clear();
        let result = random_tick(&state(15), IVec3::ZERO, |position| {
            reads.push(position.y);
            Ok(if position.y == 1 {
                block("air")
            } else if position.y > -3 {
                state(0)
            } else {
                block("sand")
            })
        })?;
        assert_eq!(result, Growth::None);
        assert_eq!(reads, [1, -1, -2, -3]);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn random_tick_reads_writes_and_random_state_match_java_26_3() -> Result<()> {
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_block_ids()?;
        let tags = SugarCaneSupportTags::load(&mut resources, &registry)?;
        assert!(tags.supports(&block("sand"))?);
        assert!(tags.supports(&block("dirt"))?);
        assert!(!tags.supports(&block("stone"))?);
        assert!(tags.supports_vegetation(&block("grass_block"))?);
        assert!(!tags.supports_vegetation(&block("stone"))?);
        let water = BlockState {
            name: "minecraft:water".into(),
            properties: [("level".into(), "0".into())].into_iter().collect(),
        };
        assert!(tags.adjacent(&water)?);
        let frosted_ice = BlockState {
            name: "minecraft:frosted_ice".into(),
            properties: [("age".into(), "0".into())].into_iter().collect(),
        };
        assert!(tags.adjacent(&frosted_ice)?);
        assert!(!tags.adjacent(&block("stone"))?);
        let version = game.join("versions/26.3");
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(metadata["id"] == "26.3", "unexpected Minecraft version");
        let temp = tempfile::tempdir()?;
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in metadata["libraries"]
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
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"
                )
            }).join("bin");
        let source = temp.path().join("SugarCaneRandomTickOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/SugarCaneRandomTickOracle.java"),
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
        let output = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(classpath)
            .arg("SugarCaneRandomTickOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "Java execution failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout)?;
        let mut cases = 0;
        for line in stdout.lines().filter(|line| line.starts_with("S ")) {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(fields.len() == 8, "invalid Java sugar cane row: {line}");
            let age: u8 = fields[1].parse()?;
            let height: i32 = fields[2].parse()?;
            let kind: usize = fields[3].parse()?;
            let seed: i64 = fields[4].parse()?;
            let mut reads = Vec::new();
            let outcome = random_tick(&state(age), IVec3::ZERO, |position| {
                reads.push(position.y.to_string());
                Ok(if position.y == 1 {
                    block(["air", "cave_air", "void_air", "stone", "water"][kind])
                } else if position.y > -height {
                    state(0)
                } else {
                    block("stone")
                })
            })?;
            let writes = match outcome {
                Growth::None => "-".to_owned(),
                Growth::Age(age) => format!("0:{age}:260"),
                Growth::Grow(_) => "1:0:3,0:0:260".to_owned(),
            };
            assert_eq!(reads.join(","), fields[5], "{line}");
            assert_eq!(writes, fields[6], "{line}");
            assert_eq!(
                native_core::random::LegacyRandom::new(seed).next_int(),
                fields[7].parse::<i32>()?,
                "{line}"
            );
            cases += 1;
        }
        ensure!(
            cases == 800,
            "unexpected Java sugar cane case count: {cases}"
        );
        let mut effects = 0;
        for line in stdout.lines().filter(|line| line.starts_with("E ")) {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(fields.len() == 5, "invalid Java neighbor row: {line}");
            let kind = crate::falling_block::FallingKind::from_id(fields[1])
                .context("unknown falling block in Java output")?;
            assert_eq!(fields[2], format!("{}:-1:2", kind.id()), "{line}");
            assert_eq!(fields[3], "true", "{line}");
            assert_eq!(
                native_core::random::LegacyRandom::new(-17).next_int(),
                fields[4].parse::<i32>()?,
                "{line}"
            );
            effects += 1;
        }
        ensure!(
            effects == 3,
            "unexpected Java falling neighbor count: {effects}"
        );
        eprintln!("Compared {cases} sugar cane random ticks with Java 26.3");
        Ok(())
    }
}
