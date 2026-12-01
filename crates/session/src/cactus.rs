//! Java 26.3 cactus growth and data-pack-defined support conditions.

use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use glam::IVec3;
use native_core::random::LegacyRandom;
use native_resources::{
    ore_feature::OreBlockTags,
    packs::{ResourceId, ResourceProvider},
};
use native_world::loaded::BlockState;

pub struct CactusSupportTags {
    blocks: OreBlockTags,
    supports_cactus: ResourceId,
    supports_flower: ResourceId,
}

impl CactusSupportTags {
    pub fn load(provider: &mut impl ResourceProvider, registry: &BTreeSet<String>) -> Result<Self> {
        let supports_cactus = ResourceId::parse("minecraft:supports_cactus")?;
        let supports_flower = ResourceId::parse("minecraft:support_override_cactus_flower")?;
        let tags = BTreeSet::from([supports_cactus.clone(), supports_flower.clone()]);
        Ok(Self {
            blocks: OreBlockTags::load(provider, registry, &tags)?,
            supports_cactus,
            supports_flower,
        })
    }

    pub(crate) fn supports(&self, state: &BlockState) -> Result<bool> {
        self.blocks.contains(&self.supports_cactus, &state.name)
    }

    pub(crate) fn supports_flower(&self, state: &BlockState) -> Result<bool> {
        self.blocks.contains(&self.supports_flower, &state.name)
    }
}

pub(crate) fn age(state: &BlockState) -> Option<u8> {
    if state.name != "minecraft:cactus" || state.properties.len() != 1 {
        return None;
    }
    let value = state.properties.get("age")?;
    let age = value.parse::<u8>().ok()?;
    (age <= 15 && *value == age.to_string()).then_some(age)
}

pub(crate) fn state(age: u8) -> BlockState {
    BlockState {
        name: "minecraft:cactus".into(),
        properties: [("age".into(), age.to_string())].into_iter().collect(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UpperGrowth {
    Cactus(IVec3),
    Flower(IVec3),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Tick {
    pub upper: Option<UpperGrowth>,
    pub age: Option<u8>,
}

/// Read the vertical column and consume flower randomness in Java's order.
/// The caller still has to apply the writes and all neighbor effects in order.
pub(crate) fn random_tick(
    current: &BlockState,
    position: IVec3,
    random: &mut LegacyRandom,
    mut read: impl FnMut(IVec3) -> Result<BlockState>,
    mut survives: impl FnMut(IVec3) -> Result<bool>,
) -> Result<Tick> {
    let current_age = age(current).context("invalid cactus state")?;
    let unchanged = Tick {
        upper: None,
        age: None,
    };
    let above = IVec3::new(
        position.x,
        position
            .y
            .checked_add(1)
            .context("cactus position overflow")?,
        position.z,
    );
    let upper = read(above)?;
    if !matches!(
        upper.name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    ) {
        return Ok(unchanged);
    }
    ensure!(
        upper.properties.is_empty(),
        "invalid air state above cactus"
    );
    let mut height = 1_i32;
    loop {
        let below = IVec3::new(
            position.x,
            position
                .y
                .checked_sub(height)
                .context("cactus position overflow")?,
            position.z,
        );
        let block = read(below)?;
        if block.name != "minecraft:cactus" {
            break;
        }
        ensure!(age(&block).is_some(), "invalid cactus column state");
        height = height.checked_add(1).context("cactus height overflow")?;
        if height == 3 && current_age == 15 {
            return Ok(unchanged);
        }
    }
    if current_age == 8 && survives(above)? {
        let chance = if height >= 3 { 0.25 } else { 0.1 };
        let upper = (random.next_double() <= chance).then_some(UpperGrowth::Flower(above));
        return Ok(Tick {
            upper,
            age: Some(9),
        });
    }
    if current_age == 15 && height < 3 {
        return Ok(Tick {
            upper: Some(UpperGrowth::Cactus(above)),
            age: Some(0),
        });
    }
    Ok(Tick {
        upper: None,
        age: (current_age < 15).then_some(current_age + 1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(name: &str) -> BlockState {
        BlockState {
            name: format!("minecraft:{name}"),
            properties: Default::default(),
        }
    }

    #[test]
    fn tall_cactus_stops_at_age_fifteen_but_younger_cactus_still_ages() -> Result<()> {
        for age in [8, 14, 15] {
            let mut reads = Vec::new();
            let mut random = LegacyRandom::new(1);
            let tick = random_tick(
                &state(age),
                IVec3::ZERO,
                &mut random,
                |position| {
                    reads.push(position.y);
                    Ok(if position.y == 1 {
                        plain("air")
                    } else if position.y > -4 {
                        state(0)
                    } else {
                        plain("sand")
                    })
                },
                |_| Ok(false),
            )?;
            assert_eq!(tick.upper, None);
            assert_eq!(tick.age, (age < 15).then_some(age + 1));
            assert_eq!(
                reads,
                if age == 15 {
                    vec![1, -1, -2]
                } else {
                    vec![1, -1, -2, -3, -4]
                }
            );
        }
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
        let tags = CactusSupportTags::load(&mut resources, &registry)?;
        assert!(tags.supports(&plain("sand"))?);
        assert!(tags.supports(&plain("red_sand"))?);
        assert!(!tags.supports(&plain("stone"))?);
        assert!(tags.supports_flower(&state(0))?);
        assert!(!tags.supports_flower(&plain("sand"))?);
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
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
                )
            })
            .join("bin");
        let source = temp.path().join("CactusRandomTickOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/CactusRandomTickOracle.java"),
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
            .arg("CactusRandomTickOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "Java execution failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout)?;
        let mut cases = 0;
        let mut flowers = [0_usize; 2];
        for line in stdout.lines().filter(|line| line.starts_with("C ")) {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(fields.len() == 11, "invalid Java cactus row: {line}");
            let age: u8 = fields[1].parse()?;
            let height: i32 = fields[2].parse()?;
            let target: usize = fields[3].parse()?;
            let side: usize = fields[4].parse()?;
            let head: usize = fields[5].parse()?;
            let seed: i64 = fields[6].parse()?;
            let mut random = LegacyRandom::new(seed);
            let mut reads = Vec::new();
            let tick = random_tick(
                &state(age),
                IVec3::ZERO,
                &mut random,
                |position| {
                    reads.push(position.y.to_string());
                    Ok(if position.y == 1 {
                        plain(["air", "cave_air", "void_air", "stone", "water"][target])
                    } else if position.y > -height {
                        state(0)
                    } else {
                        plain("sand")
                    })
                },
                |_| Ok(side == 0 && head == 0),
            )?;
            let mut writes = Vec::new();
            match tick.upper {
                Some(UpperGrowth::Cactus(_)) => writes.push("1:minecraft:cactus:0:3".to_owned()),
                Some(UpperGrowth::Flower(_)) => {
                    writes.push("1:minecraft:cactus_flower:-:3".to_owned());
                    flowers[usize::from(height >= 3)] += 1;
                }
                None => {}
            }
            if let Some(age) = tick.age {
                writes.push(format!("0:minecraft:cactus:{age}:260"));
            }
            assert_eq!(reads.join(","), fields[7], "{line}");
            assert_eq!(
                if writes.is_empty() {
                    "-".into()
                } else {
                    writes.join(",")
                },
                fields[8],
                "{line}"
            );
            assert_eq!(
                usize::from(matches!(tick.upper, Some(UpperGrowth::Cactus(_)))),
                fields[9].parse::<usize>()?,
                "{line}"
            );
            assert_eq!(random.next_int(), fields[10].parse::<i32>()?, "{line}");
            cases += 1;
        }
        ensure!(cases == 9_600, "unexpected Java cactus case count: {cases}");
        ensure!(
            flowers.iter().all(|count| *count > 0),
            "flower cases were not exercised"
        );
        eprintln!("Compared {cases} cactus random ticks with Java 26.3");
        Ok(())
    }
}
