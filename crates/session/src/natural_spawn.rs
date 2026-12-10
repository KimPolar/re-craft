//! Java 26.3 natural-spawn limits and initial chunk positions.

use anyhow::{Context, Result};
use glam::IVec3;
use native_core::random::LegacyRandom;
use native_resources::entity_category::EntityCategory;
use native_world::loaded::ChunkPos;

/// The iteration order used by NaturalSpawner, excluding MISC.
pub const CATEGORIES: [EntityCategory; 7] = [
    EntityCategory::Monster,
    EntityCategory::Creature,
    EntityCategory::Ambient,
    EntityCategory::Axolotls,
    EntityCategory::UndergroundWaterCreature,
    EntityCategory::WaterCreature,
    EntityCategory::WaterAmbient,
];

const CHUNK_AREA: i32 = 17 * 17;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CategoryProperties {
    pub max_per_chunk: i32,
    pub friendly: bool,
    pub persistent: bool,
}

pub const fn category_properties(category: EntityCategory) -> CategoryProperties {
    let (max_per_chunk, friendly, persistent) = match category {
        EntityCategory::Monster => (70, false, false),
        EntityCategory::Creature => (10, true, true),
        EntityCategory::Ambient => (15, true, false),
        EntityCategory::Axolotls => (5, true, false),
        EntityCategory::UndergroundWaterCreature => (5, true, false),
        EntityCategory::WaterCreature => (5, true, false),
        EntityCategory::WaterAmbient => (20, true, false),
        EntityCategory::Misc => (-1, true, true),
    };
    CategoryProperties {
        max_per_chunk,
        friendly,
        persistent,
    }
}

fn index(category: EntityCategory) -> Option<usize> {
    CATEGORIES
        .iter()
        .position(|&candidate| candidate == category)
}

/// Counts supplied here must come from Java-equivalent live entity tracking.
/// Constructing this value does not prove that any loaded world is complete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlobalSpawnCaps {
    spawnable_chunks: i32,
    counts: [i32; 7],
}

impl GlobalSpawnCaps {
    /// `counts` follows the order in [`CATEGORIES`].
    pub fn new(spawnable_chunks: i32, counts: [i32; 7]) -> Self {
        Self {
            spawnable_chunks,
            counts,
        }
    }

    pub fn limit(&self, category: EntityCategory) -> Option<i32> {
        index(category)?;
        Some(
            category_properties(category)
                .max_per_chunk
                .wrapping_mul(self.spawnable_chunks)
                / CHUNK_AREA,
        )
    }

    pub fn can_spawn(&self, category: EntityCategory) -> Option<bool> {
        let index = index(category)?;
        Some(self.counts[index] < self.limit(category)?)
    }

    /// `spawn_enemies` and `spawn_persistent` are the two booleans passed by
    /// ServerChunkCache; this does not evaluate per-player local caps.
    pub fn select(&self, spawn_enemies: bool, spawn_persistent: bool) -> SpawnCategorySelection {
        let mut mask = 0_u8;
        for (i, category) in CATEGORIES.into_iter().enumerate() {
            let properties = category_properties(category);
            if (spawn_enemies || properties.friendly)
                && (spawn_persistent || !properties.persistent)
                && self.counts[i]
                    < properties.max_per_chunk.wrapping_mul(self.spawnable_chunks) / CHUNK_AREA
            {
                mask |= 1 << i;
            }
        }
        SpawnCategorySelection(mask)
    }
}

/// Compact immutable selection; iteration retains vanilla's category order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpawnCategorySelection(u8);

impl SpawnCategorySelection {
    pub fn contains(self, category: EntityCategory) -> bool {
        index(category).is_some_and(|i| self.0 & (1 << i) != 0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = EntityCategory> {
        CATEGORIES
            .into_iter()
            .enumerate()
            .filter_map(move |(i, category)| (self.0 & (1 << i) != 0).then_some(category))
    }
}

/// Sample NaturalSpawner's initial position in a chunk. The height callback
/// must return Java's current WORLD_SURFACE highest block at absolute X/Z.
/// Callers must establish that the chunk and heightmap are current.
pub fn sample_position(
    random: &mut LegacyRandom,
    chunk: ChunkPos,
    min_y: i32,
    mut surface_height: impl FnMut(i32, i32) -> Result<i32>,
) -> Result<IVec3> {
    let x = chunk
        .x
        .wrapping_mul(16)
        .wrapping_add(random.next_int_bound(16).expect("positive bound"));
    let z = chunk
        .z
        .wrapping_mul(16)
        .wrapping_add(random.next_int_bound(16).expect("positive bound"));
    let top = surface_height(x, z)?.wrapping_add(1);
    let bound = top.wrapping_sub(min_y).wrapping_add(1);
    let y = min_y.wrapping_add(
        random
            .next_int_bound(bound)
            .context("invalid natural spawn height range")?,
    );
    Ok(IVec3::new(x, y, z))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_limits_distinguish_hostile_and_persistent_categories() {
        let caps = GlobalSpawnCaps::new(289, [0; 7]);
        assert_eq!(caps.limit(EntityCategory::Monster), Some(70));
        assert_eq!(caps.limit(EntityCategory::Misc), None);
        let selected = caps.select(false, false);
        assert!(!selected.contains(EntityCategory::Monster));
        assert!(!selected.contains(EntityCategory::Creature));
        assert_eq!(selected.iter().count(), 5);
        assert!(
            GlobalSpawnCaps::new(0, [0; 7])
                .select(true, true)
                .is_empty()
        );
    }

    #[test]
    fn failed_height_lookup_preserves_the_already_consumed_draws() {
        let mut actual = LegacyRandom::new(42);
        let mut expected = actual.clone();
        expected.next_int_bound(16);
        expected.next_int_bound(16);
        assert!(
            sample_position(&mut actual, ChunkPos { x: 1, z: -1 }, 0, |_, _| {
                anyhow::bail!("height unavailable")
            })
            .is_err()
        );
        assert_eq!(actual.next_int(), expected.next_int());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn sampled_positions_and_invalid_ranges_match_java() -> anyhow::Result<()> {
        use anyhow::ensure;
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
        let source = temp.path().join("NaturalSpawnPositionOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/NaturalSpawnPositionOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "position oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("NaturalSpawnPositionOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "position oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout)?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("P ") || line.starts_with("E "))
            .collect();
        ensure!(rows.len() == 1_572, "unexpected Java position row count");
        let mut invalid = 0;
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            if fields[0] == "P" {
                ensure!(fields.len() == 10, "invalid Java position row: {row}");
                let min: i32 = fields[1].parse()?;
                let range: i32 = fields[2].parse()?;
                let chunk = ChunkPos {
                    x: fields[3].parse()?,
                    z: fields[4].parse()?,
                };
                let seed: i64 = fields[5].parse()?;
                let expected =
                    IVec3::new(fields[6].parse()?, fields[7].parse()?, fields[8].parse()?);
                let mut random = LegacyRandom::new(seed);
                let mut queried = None;
                let actual = sample_position(&mut random, chunk, min, |x, z| {
                    queried = Some((x, z));
                    Ok(min - 1
                        + (x.rem_euclid(16) * 31 + z.rem_euclid(16) * 17).rem_euclid(range + 1))
                })?;
                assert_eq!(actual, expected, "{row}");
                assert_eq!(queried, Some((expected.x, expected.z)), "{row}");
                assert_eq!(random.next_int(), fields[9].parse::<i32>()?, "{row}");
            } else {
                ensure!(fields.len() == 6, "invalid Java error row: {row}");
                let min: i32 = fields[1].parse()?;
                let chunk = ChunkPos {
                    x: fields[2].parse()?,
                    z: fields[3].parse()?,
                };
                let mut random = LegacyRandom::new(fields[4].parse()?);
                assert!(
                    sample_position(&mut random, chunk, min, |_, _| Ok(min - 2)).is_err(),
                    "{row}"
                );
                assert_eq!(random.next_int(), fields[5].parse::<i32>()?, "{row}");
                invalid += 1;
            }
        }
        ensure!(invalid == 36, "invalid range cases were not all tested");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn category_filters_and_integer_limits_match_java() -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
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
        let source = temp.path().join("NaturalSpawnCategoryOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/NaturalSpawnCategoryOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "category oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("NaturalSpawnCategoryOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "category oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout)?;
        let properties: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("K "))
            .collect();
        ensure!(properties.len() == 8, "unexpected Java category count");
        for (row, category) in properties
            .into_iter()
            .zip(CATEGORIES.into_iter().chain([EntityCategory::Misc]))
        {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 5, "invalid category row: {row}");
            let actual = category_properties(category);
            assert_eq!(category.as_str(), fields[1], "{row}");
            assert_eq!(actual.max_per_chunk, fields[2].parse::<i32>()?, "{row}");
            assert_eq!(actual.friendly, fields[3].parse::<bool>()?, "{row}");
            assert_eq!(actual.persistent, fields[4].parse::<bool>()?, "{row}");
        }
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("C "))
            .collect();
        ensure!(rows.len() == 364, "unexpected Java spawn filter row count");
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 6, "invalid spawn filter row: {row}");
            let chunks: i32 = fields[1].parse()?;
            let enemies: bool = fields[2].parse()?;
            let persistent: bool = fields[3].parse()?;
            let counts: Vec<i32> = fields[4]
                .split(',')
                .map(str::parse)
                .collect::<std::result::Result<_, _>>()?;
            let counts: [i32; 7] = counts
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid spawn counts: {row}"))?;
            let caps = GlobalSpawnCaps::new(chunks, counts);
            let selected = caps.select(enemies, persistent);
            let names: Vec<_> = selected.iter().map(EntityCategory::as_str).collect();
            let actual = if names.is_empty() {
                "-".into()
            } else {
                names.join(",")
            };
            assert_eq!(actual, fields[5], "{row}");
            for category in CATEGORIES {
                let properties = category_properties(category);
                let filtered = caps.can_spawn(category).unwrap()
                    && (enemies || properties.friendly)
                    && (persistent || !properties.persistent);
                assert_eq!(selected.contains(category), filtered, "{row}");
            }
        }
        Ok(())
    }
}
