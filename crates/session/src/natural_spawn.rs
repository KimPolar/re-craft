//! Java 26.3 natural-spawn limits and initial chunk positions.

use anyhow::{Context, Result};
use glam::IVec3;
use native_core::random::LegacyRandom;
use native_resources::{
    entity_category::EntityCategory, mob_spawns::NaturalMobSpawns, packs::ResourceId,
};
use native_world::loaded::ChunkPos;

use crate::{
    entity_lookup::EntityLookup, entity_sections::EntitySections, local_spawn_caps::LocalSpawnCaps,
    spawn_potential::SpawnPotential,
};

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

/// Java excludes either kind of persistent mob from the initial spawn count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExistingSpawnEntityKind {
    NonMob,
    Mob {
        persistence_required: bool,
        custom_persistence: bool,
    },
}

/// An entity observed during `NaturalSpawner.createState`. The caller must
/// obtain these facts from the live entity, its actual FULL chunk, the active
/// data packs, and the matching player's spawning range.
pub struct ExistingSpawnEntity<'a> {
    pub position: IVec3,
    pub entity: &'a ResourceId,
    pub category: EntityCategory,
    pub kind: ExistingSpawnEntityKind,
    pub full_chunk_available: bool,
    pub player_near_chunk: bool,
    /// Not needed for entities that Java excludes before looking up costs.
    pub settings: Option<&'a NaturalMobSpawns>,
}

/// One spawn pass, joining global counts, the single-player local cap, and
/// density charges. It does not itself discover or simulate live entities.
#[derive(Clone, Debug)]
pub struct NaturalSpawnState {
    global: GlobalSpawnCaps,
    misc_count: i32,
    local: LocalSpawnCaps,
    potential: SpawnPotential,
}

impl NaturalSpawnState {
    pub fn new(spawnable_chunks: i32) -> Self {
        Self {
            global: GlobalSpawnCaps::new(spawnable_chunks, [0; 7]),
            misc_count: 0,
            local: LocalSpawnCaps::default(),
            potential: SpawnPotential::default(),
        }
    }

    /// Collect an observed live lookup in Java's tracking order. The caller
    /// must establish that every entity and its current state are represented;
    /// a lookup built from saved records alone does not establish that fact.
    pub fn from_entity_lookup<'world, T>(
        spawnable_chunks: i32,
        lookup: &'world EntityLookup<T>,
        mut observe: impl FnMut(&'world T) -> Result<ExistingSpawnEntity<'world>>,
    ) -> Result<Self> {
        let mut state = Self::new(spawnable_chunks);
        for tracked in lookup.iter() {
            state.add_existing(observe(tracked.value())?)?;
        }
        Ok(state)
    }

    /// Collect current entity states after the owner has delivered all real
    /// section and visibility events for this spawn pass.
    pub fn from_entity_sections<'world, T>(
        spawnable_chunks: i32,
        sections: &'world EntitySections<T>,
        mut observe: impl FnMut(&'world T) -> Result<ExistingSpawnEntity<'world>>,
    ) -> Result<Self> {
        Self::from_entity_lookup(spawnable_chunks, sections.visible(), |uuid| {
            let entity = sections
                .entity(*uuid)
                .context("tracked entity is missing")?;
            observe(entity)
        })
    }

    fn add_count(&mut self, category: EntityCategory) {
        if let Some(index) = index(category) {
            self.global.counts[index] = self.global.counts[index].wrapping_add(1);
        } else {
            self.misc_count = self.misc_count.wrapping_add(1);
        }
    }

    pub fn count(&self, category: EntityCategory) -> i32 {
        index(category).map_or(self.misc_count, |index| self.global.counts[index])
    }

    pub fn add_existing(&mut self, observed: ExistingSpawnEntity<'_>) -> Result<()> {
        if observed.category == EntityCategory::Misc || !observed.full_chunk_available {
            return Ok(());
        }
        let is_mob = match observed.kind {
            ExistingSpawnEntityKind::NonMob => false,
            ExistingSpawnEntityKind::Mob {
                persistence_required,
                custom_persistence,
            } => {
                if persistence_required || custom_persistence {
                    return Ok(());
                }
                true
            }
        };
        let settings = observed
            .settings
            .context("natural spawn settings are unavailable")?;
        self.potential
            .add_existing(observed.position, observed.entity, settings);
        if is_mob {
            self.local
                .add_mob(observed.category, observed.player_near_chunk);
        }
        self.add_count(observed.category);
        Ok(())
    }

    /// Capture once at the beginning of the chunk-spawning loop, as Java does.
    /// Later successful spawns do not change a previously returned selection.
    pub fn select_categories(
        &self,
        spawn_enemies: bool,
        spawn_persistent: bool,
    ) -> SpawnCategorySelection {
        self.global.select(spawn_enemies, spawn_persistent)
    }

    pub fn local_allows(&self, category: EntityCategory, player_near_chunk: bool) -> bool {
        self.local.can_spawn(category, player_near_chunk)
    }

    pub fn can_spawn(
        &mut self,
        position: IVec3,
        entity: &ResourceId,
        settings: &NaturalMobSpawns,
    ) -> bool {
        self.potential.can_spawn(position, entity, settings)
    }

    /// Record a successfully finalized mob using its final type and position.
    pub fn after_spawn(
        &mut self,
        position: IVec3,
        entity: &ResourceId,
        category: EntityCategory,
        player_near_chunk: bool,
        settings: &NaturalMobSpawns,
    ) {
        self.potential.after_spawn(position, entity, settings);
        self.add_count(category);
        self.local.add_mob(category, player_near_chunk);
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
    fn tracked_entities_are_collected_in_registration_order() -> Result<()> {
        use native_resources::mob_spawns::NaturalMobSpawnLayer;
        use serde_json::json;

        let mut settings = NaturalMobSpawns::default();
        settings.apply(
            NaturalMobSpawnLayer::from_attributes(
                &json!({"gameplay/natural_mob_spawns": {
                    "spawns_by_category": {},
                    "spawn_costs": {
                        "minecraft:pig": {"energy_budget": 1.0, "charge": 1.0e16},
                        "minecraft:cow": {"energy_budget": 1.0, "charge": 1.0},
                        "minecraft:sheep": {"energy_budget": 1.0, "charge": -1.0e16}
                    }
                }}),
                |_| Some(false),
            )?
            .expect("natural spawning attributes"),
        );
        let entities = [
            ResourceId::parse("minecraft:pig")?,
            ResourceId::parse("minecraft:cow")?,
            ResourceId::parse("minecraft:sheep")?,
        ];
        let mut lookup = EntityLookup::default();
        for (index, entity) in entities.iter().enumerate() {
            assert!(lookup.add(index as i32, [0, 0, 0, index as i32], entity));
        }
        let collect = |lookup: &EntityLookup<&ResourceId>| {
            NaturalSpawnState::from_entity_lookup(289, lookup, |entity| {
                Ok(ExistingSpawnEntity {
                    position: IVec3::X,
                    entity,
                    category: EntityCategory::Creature,
                    kind: ExistingSpawnEntityKind::Mob {
                        persistence_required: false,
                        custom_persistence: false,
                    },
                    full_chunk_available: true,
                    player_near_chunk: true,
                    settings: Some(&settings),
                })
            })
        };
        let first = collect(&lookup)?;
        assert_eq!(first.count(EntityCategory::Creature), 3);
        assert_eq!(first.potential.energy_change(IVec3::ZERO, 1.0), 0.0);

        lookup.remove(1, [0, 0, 0, 1]);
        assert!(lookup.add(1, [0, 0, 0, 1], &entities[1]));
        let second = collect(&lookup)?;
        assert_eq!(second.count(EntityCategory::Creature), 3);
        assert_eq!(second.potential.energy_change(IVec3::ZERO, 1.0), 1.0);
        Ok(())
    }

    #[test]
    fn spawn_counts_follow_section_visibility_and_movement() -> Result<()> {
        use crate::{
            chunk_visibility::EntityVisibility,
            entity_sections::{EntityOrigin, EntitySections, NewEntity},
        };
        use native_world::loaded::BlockPosition;

        let pig = ResourceId::parse("minecraft:pig")?;
        let settings = NaturalMobSpawns::default();
        let mut sections = EntitySections::default();
        let uuid = [1, 2, 3, 4];
        assert!(sections.add(
            NewEntity {
                id: 8,
                uuid,
                block_position: BlockPosition { x: 0, y: 64, z: 0 },
                always_ticking: false,
                origin: EntityOrigin::Loaded,
                value: pig,
            },
            |_| {},
        ));
        let collect = |sections: &EntitySections<ResourceId>| {
            NaturalSpawnState::from_entity_sections(289, sections, |entity| {
                Ok(ExistingSpawnEntity {
                    position: IVec3::new(0, 64, 0),
                    entity,
                    category: EntityCategory::Creature,
                    kind: ExistingSpawnEntityKind::Mob {
                        persistence_required: false,
                        custom_persistence: false,
                    },
                    full_chunk_available: true,
                    player_near_chunk: true,
                    settings: Some(&settings),
                })
            })
        };
        assert_eq!(collect(&sections)?.count(EntityCategory::Creature), 0);
        sections.set_chunk_visibility(
            ChunkPos { x: 0, z: 0 },
            EntityVisibility::Tracked,
            |_| {},
        )?;
        assert_eq!(collect(&sections)?.count(EntityCategory::Creature), 1);
        sections.move_entity(uuid, BlockPosition { x: 16, y: 64, z: 0 }, |_| {})?;
        assert_eq!(collect(&sections)?.count(EntityCategory::Creature), 0);
        Ok(())
    }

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

    #[test]
    fn spawn_state_counts_only_eligible_entities_and_keeps_selected_snapshot() -> Result<()> {
        let settings = NaturalMobSpawns::default();
        let zombie = ResourceId::parse("minecraft:zombie")?;
        let mut state = NaturalSpawnState::new(289);
        let observed = |kind, full_chunk_available, settings| ExistingSpawnEntity {
            position: IVec3::ZERO,
            entity: &zombie,
            category: EntityCategory::Monster,
            kind,
            full_chunk_available,
            player_near_chunk: true,
            settings,
        };
        state.add_existing(observed(
            ExistingSpawnEntityKind::Mob {
                persistence_required: true,
                custom_persistence: false,
            },
            true,
            None,
        ))?;
        state.add_existing(observed(ExistingSpawnEntityKind::NonMob, false, None))?;
        assert_eq!(state.count(EntityCategory::Monster), 0);
        assert!(
            state
                .add_existing(observed(ExistingSpawnEntityKind::NonMob, true, None))
                .is_err()
        );
        assert_eq!(state.count(EntityCategory::Monster), 0);
        for _ in 0..69 {
            state.add_existing(observed(
                ExistingSpawnEntityKind::Mob {
                    persistence_required: false,
                    custom_persistence: false,
                },
                true,
                Some(&settings),
            ))?;
        }
        let selected = state.select_categories(true, true);
        assert!(selected.contains(EntityCategory::Monster));
        assert!(state.local_allows(EntityCategory::Monster, true));
        state.after_spawn(
            IVec3::ZERO,
            &zombie,
            EntityCategory::Monster,
            true,
            &settings,
        );
        assert_eq!(state.count(EntityCategory::Monster), 70);
        assert!(selected.contains(EntityCategory::Monster));
        assert!(
            !state
                .select_categories(true, true)
                .contains(EntityCategory::Monster)
        );
        assert!(!state.local_allows(EntityCategory::Monster, true));
        Ok(())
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
