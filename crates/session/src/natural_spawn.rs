//! Java 26.3's global natural-spawn category limits.

use native_resources::entity_category::EntityCategory;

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
