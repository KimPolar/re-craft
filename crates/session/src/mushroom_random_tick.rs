//! Java 26.3 mushroom spreading decisions and support tag.

use std::collections::BTreeSet;

use anyhow::{Result, ensure};
use glam::IVec3;
use native_core::random::LegacyRandom;
use native_resources::{
    ore_feature::OreBlockTags,
    packs::{ResourceId, ResourceProvider},
};
use native_world::loaded::BlockState;

pub struct MushroomSupportTags {
    blocks: OreBlockTags,
    override_light: ResourceId,
}

impl MushroomSupportTags {
    pub fn load(provider: &mut impl ResourceProvider, registry: &BTreeSet<String>) -> Result<Self> {
        let override_light = ResourceId::parse("minecraft:overrides_mushroom_light_requirement")?;
        Ok(Self {
            blocks: OreBlockTags::load(
                provider,
                registry,
                &BTreeSet::from([override_light.clone()]),
            )?,
            override_light,
        })
    }

    pub(crate) fn overrides_light(&self, state: &BlockState) -> Result<bool> {
        self.blocks.contains(&self.override_light, &state.name)
    }
}

pub(crate) fn is_mushroom(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:brown_mushroom" | "minecraft:red_mushroom"
    ) && state.properties.is_empty()
}

pub(crate) trait MushroomTickWorld {
    fn can_spread(&mut self, position: IVec3, state: &BlockState) -> Result<bool>;
    fn is_empty(&mut self, position: IVec3) -> Result<bool>;
    fn can_survive(&mut self, position: IVec3) -> Result<bool>;
}

fn offset(position: IVec3, random: &mut LegacyRandom) -> IVec3 {
    let dx = random.next_int_bound(3).expect("positive bound") - 1;
    let dy = random.next_int_bound(2).expect("positive bound")
        - random.next_int_bound(2).expect("positive bound");
    let dz = random.next_int_bound(3).expect("positive bound") - 1;
    IVec3::new(
        position.x.wrapping_add(dx),
        position.y.wrapping_add(dy),
        position.z.wrapping_add(dz),
    )
}

/// Return Java's selected target. The caller applies the flag-2 write and
/// its light and shape callbacks after the random choices are complete.
pub(crate) fn random_tick(
    world: &mut impl MushroomTickWorld,
    state: &BlockState,
    position: IVec3,
    random: &mut LegacyRandom,
) -> Result<Option<IVec3>> {
    ensure!(is_mushroom(state), "invalid mushroom state");
    if random.next_int_bound(25).expect("positive bound") != 0
        || !world.can_spread(position, state)?
    {
        return Ok(None);
    }
    let mut base = position;
    let mut candidate = offset(base, random);
    for _ in 0..4 {
        if world.is_empty(candidate)? && world.can_survive(candidate)? {
            base = candidate;
        }
        candidate = offset(base, random);
    }
    if world.is_empty(candidate)? && world.can_survive(candidate)? {
        Ok(Some(candidate))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct World {
        mode: i32,
        count: i32,
        reads: Vec<String>,
    }

    fn coords(position: IVec3) -> String {
        format!("{},{},{}", position.x, position.y, position.z)
    }

    impl MushroomTickWorld for World {
        fn can_spread(&mut self, _: IVec3, _: &BlockState) -> Result<bool> {
            self.reads.push("C".into());
            Ok(self.count < 5)
        }

        fn is_empty(&mut self, position: IVec3) -> Result<bool> {
            self.reads.push(format!("E{}", coords(position)));
            Ok(self.mode != 1
                && (self.mode != 4
                    || (position.x * 3 + position.y * 5 + position.z * 7).rem_euclid(4) != 0))
        }

        fn can_survive(&mut self, position: IVec3) -> Result<bool> {
            let below = position - IVec3::Y;
            self.reads.push(format!("S{}", coords(below)));
            self.reads.push(format!("L{}", coords(position)));
            let supported = self.mode != 3
                && (self.mode != 4 || (below.x + below.y + below.z).rem_euclid(4) != 0);
            Ok(self.mode != 2 && supported)
        }
    }

    #[test]
    fn rejected_roll_does_not_inspect_the_world() {
        let state = BlockState {
            name: "minecraft:brown_mushroom".into(),
            properties: Default::default(),
        };
        for seed in 0..256 {
            let mut random = LegacyRandom::new(seed);
            let mut expected = random.clone();
            if expected.next_int_bound(25) == Some(0) {
                continue;
            }
            let mut world = World {
                mode: 0,
                count: 0,
                reads: Vec::new(),
            };
            assert_eq!(
                random_tick(&mut world, &state, IVec3::ZERO, &mut random).unwrap(),
                None
            );
            assert!(world.reads.is_empty());
            assert_eq!(random.next_int(), expected.next_int());
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn spreading_choices_and_random_state_match_java() -> Result<()> {
        use anyhow::Context;
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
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
        let source = temp.path().join("MushroomRandomTickOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/MushroomRandomTickOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "mushroom oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("MushroomRandomTickOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "mushroom oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        let mut cases = 0;
        let mut placed = 0;
        for line in text.lines().filter(|line| line.starts_with("M ")) {
            let fields: Vec<_> = line.split_whitespace().collect();
            let ["M", kind, mode, count, seed, reads, target, next] = fields.as_slice() else {
                anyhow::bail!("invalid mushroom oracle output: {line}")
            };
            let state = BlockState {
                name: format!("minecraft:{kind}_mushroom"),
                properties: Default::default(),
            };
            let mut world = World {
                mode: mode.parse()?,
                count: count.parse()?,
                reads: Vec::new(),
            };
            let mut random = LegacyRandom::new(seed.parse()?);
            let result = random_tick(&mut world, &state, IVec3::splat(8), &mut random)?;
            let actual_reads = if world.reads.is_empty() {
                "-".into()
            } else {
                world.reads.join(";")
            };
            assert_eq!(actual_reads, *reads, "{line}");
            assert_eq!(result.map_or_else(|| "-".into(), coords), *target, "{line}");
            assert_eq!(random.next_int(), next.parse::<i32>()?, "{line}");
            placed += usize::from(result.is_some());
            cases += 1;
        }
        assert_eq!(cases, 7_680);
        ensure!(placed > 0, "mushroom oracle did not place a block");
        Ok(())
    }
}
