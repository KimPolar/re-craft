//! Intermediate terrain, selected features and lighting for fresh worlds.
//! Full structure and feature coverage, persistence and playable world
//! integration are not yet implemented.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result, bail, ensure};
use glam::IVec3;
use native_core::beardifier::Beardifier;
use native_core::random::DecorationRandom;
use native_persistence::heightmap::BlockHeightFlags;
use native_resources::{
    biome_source::{BiomeSource, ClimateVolume},
    carver::{CarvingMask, schedule::CarverCache},
    density::DensityEvaluator,
    feature_order::{FeatureSchedule, SelectedFeature},
    noise_stage::{BaseNoiseColumn, NoiseMaterial, NoiseStageGenerator},
    packs::{ResourceId, ResourceProvider},
    structure_start::{
        BiomeQuery, Heightmap, SimpleStructure, SimpleStructureStart, StartEnvironment,
    },
    surface_pass::{SurfaceBlockKind, SurfaceStageChunk, apply_surface},
    surface_rules::{SeededSurfaceInputs, SurfaceRule, SurfaceRuleCompiler},
};
use native_world::biome_zoom::{BiomeZoomCache, obfuscate_seed, quart_position};
use serde_json::Value;

mod captured_postprocessing;
mod carving;
pub mod chunk_ticks;
mod entity_order;
mod generated_armor_stand;
mod generated_barrel;
mod generated_beehive;
mod generated_brushable;
mod generated_chest;
mod generated_creature_random;
mod generated_cushion;
mod generated_decorated_pot;
mod generated_dispenser;
mod generated_donkey;
mod generated_drowned;
mod generated_farm_animal;
mod generated_hopper;
mod generated_horse;
mod generated_hut_mobs;
mod generated_hut_piece;
mod generated_minecart;
mod generated_mineshaft_piece;
mod generated_potent_sulfur;
mod generated_sheep;
mod generated_spawner;
mod generated_trial_spawner;
mod generated_turtle;
mod generated_vault;
mod generated_village_villager;
mod generated_zombie_nautilus;
pub mod jigsaw;
mod live_light;
mod local_difficulty;
pub mod mineshaft;
mod mob_collision;
mod mob_obstruction;
mod mob_placement;
mod mob_spawner;
pub mod ocean_ruin;
mod ore;
#[cfg(all(feature = "worldgen-oracle", debug_assertions))]
pub use ore::portal_oracle;
pub(crate) use ore::{directional_multiface_support, generation_face_sturdy};

pub(crate) fn mushroom_support_solid_render(
    state: &native_world::loaded::BlockState,
) -> Result<bool> {
    if state.name == "minecraft:glass" {
        ensure!(state.properties.is_empty(), "invalid glass state");
        return Ok(false);
    }
    if matches!(
        state.name.as_str(),
        "minecraft:grass_block" | "minecraft:podzol" | "minecraft:mycelium"
    ) {
        ensure!(
            state.properties.len() == 1
                && matches!(
                    state.properties.get("snowy").map(String::as_str),
                    Some("true" | "false")
                ),
            "invalid snowy mushroom support"
        );
        return Ok(true);
    }
    if matches!(
        state.name.as_str(),
        "minecraft:crimson_nylium" | "minecraft:warped_nylium"
    ) {
        ensure!(state.properties.is_empty(), "invalid nylium state");
        return Ok(true);
    }
    Ok(ore::monster_block_flags(state)?.1)
}
pub mod postprocessing;
pub mod postprocessing_drops;
mod postprocessing_world;
#[cfg(test)]
pub(crate) use postprocessing_world::tests::java_results_with_args as java_worldgen_test_results;
#[cfg(all(test, target_os = "windows"))]
pub(crate) use postprocessing_world::tests::java_results_with_args as postprocessing_java_results;
pub(crate) use postprocessing_world::{
    fence_connection, inert_generated_full_cube, inert_generated_pillar, speleothem_thickness,
    wall_shape_after_neighbor,
};
pub mod ruined_portal;
mod saved_light_batch;
pub mod saved_postprocessing;
pub mod saved_structure_starts;
pub mod schedule;
pub mod shipwreck;
pub mod structure_batch;
mod structure_data;
mod structure_hash_order;
pub mod structure_references;
mod template_entities;
pub mod template_feature;
mod terrain_batch;
pub mod tick_index;
pub use captured_postprocessing::{
    CapturedConvertedChunkData, CapturedConvertedChunkPreview, CapturedPostprocessedChunkData,
};
pub use carving::CarverBlockState;
pub use generated_barrel::GeneratedBarrel;
pub use generated_beehive::GeneratedBeeNest;
pub use generated_brushable::GeneratedBrushable;
pub use generated_chest::{GeneratedEmptyChest, GeneratedLootChest};
pub use generated_creature_random::{FreshCreatureRandom, fresh_entity_uuid_from_entropy};
pub use generated_decorated_pot::GeneratedDecoratedPot;
pub use generated_dispenser::GeneratedDispenser;
pub use generated_donkey::draft_fresh_donkey;
pub use generated_drowned::draft_fresh_structure_drowned;
pub use generated_farm_animal::{draft_fresh_farm_animal, draft_fresh_jockey_chicken};
pub use generated_hopper::GeneratedHopper;
pub use generated_horse::draft_fresh_horse;
pub use generated_hut_mobs::{draft_fresh_hut_cat, draft_fresh_hut_witch};
pub use generated_hut_piece::SavedSwampHutPiece;
pub use generated_minecart::draft_fresh_mineshaft_chest_minecart;
pub use generated_mineshaft_piece::SavedMineshaftPiece;
pub use generated_potent_sulfur::GeneratedPotentSulfur;
pub use generated_sheep::draft_fresh_sheep;
pub use generated_spawner::{GeneratedCaveSpiderSpawner, GeneratedMonsterSpawner};
pub use generated_trial_spawner::GeneratedTrialSpawner;
pub use generated_turtle::draft_fresh_turtle;
pub use generated_vault::GeneratedVault;
pub use generated_zombie_nautilus::draft_fresh_structure_zombie_nautilus;
pub use live_light::ObservedLightEdit;
pub use local_difficulty::LocalDifficulty;
pub use mob_placement::{
    GeneratedCreatureCollisionProgress, GeneratedCreatureInstanceRuleProgress,
    GeneratedCreatureObstructionProgress, GeneratedCreaturePose, GeneratedCreatureProbe,
    GeneratedCreatureProbeProgress, GeneratedCreatureRuleProgress, GeneratedCreatureTerrainGuard,
    GeneratedHeightmapRevision, GeneratedMobHeightmapPriming, GeneratedMobPlacementView,
};
pub use mob_spawner::{
    FreshCreatureConstruction, GeneratedSheepSpawner, SheepSpawnInputs, SheepSpawnProgress,
};
pub use ore::{
    DecorationRegion, MixedHutOceanPlacementContext, MixedJigsawPlacementContext,
    MixedMineshaftPlacementContext, MixedOceanRuinPlacement, MixedPortalPlacementContext,
    OceanRuinPlacementContext, PlacedDecorationFeature, PortalPlacementResources,
    PreparedDecoration, PreparedJigsawResources, PreparedPortalPlacement,
    ScheduledDecorationFeature,
};
pub use postprocessing_world::{
    CapturedGenerationBlockWrite, CapturedGenerationWriteKind, CapturedPostprocessingFeatureInput,
    CapturedTerrainAppend, GeneratedLavaRules, GeneratedLightInvariantFeatureProof,
    GeneratedNoLightTaskFeatureProof, GeneratedPostprocessing, GeneratedTerrainAppendProof,
    InitialBonusChestAttempt, ObservedMixedFeatureEffects, PostprocessedGeneratedRegion,
    PostprocessedTickRebase, PostprocessingAttempt, PreparedPostprocessedTickRebase,
};
pub use terrain_batch::{
    FreshBatchLight, FreshTerrainBatch, PostprocessedChunkComponents, PostprocessedChunkDraft,
    PostprocessingExpansionCheckpoint, feature_entity_evidence,
};

/// Block entities created by a monster-room feature in intermediate terrain.
#[derive(Clone, Debug)]
pub enum GeneratedMonsterRoomEntity {
    Chest(GeneratedLootChest),
    EmptyChest(GeneratedEmptyChest),
    Spawner(GeneratedMonsterSpawner),
    CaveSpiderSpawner(GeneratedCaveSpiderSpawner),
    Brushable(GeneratedBrushable),
    Vault(GeneratedVault),
    DecoratedPot(GeneratedDecoratedPot),
    Barrel(GeneratedBarrel),
    Hopper(GeneratedHopper),
    Dispenser(GeneratedDispenser),
    TrialSpawner(GeneratedTrialSpawner),
    /// A protochunk DUMMY chest not yet materialized by getBlockEntity.
    PendingChest {
        position: [i32; 3],
        state: native_world::loaded::BlockState,
    },
    /// A protochunk DUMMY sulfur entity awaiting LevelChunk promotion.
    PendingPotentSulfur {
        position: [i32; 3],
        state: native_world::loaded::BlockState,
    },
    /// A freshly generated End gateway that has been materialized.
    Gateway {
        position: [i32; 3],
        exit: Option<[i32; 3]>,
        exact: bool,
    },
    /// A protochunk gateway placeholder awaiting materialization.
    PendingGateway { position: [i32; 3] },
}

/// Result of serializing one generation-time entity. Java does not add a
/// passenger as a separate protochunk entry; a saved compound can be empty.
#[derive(Clone)]
pub enum GeneratedEntityRecord {
    Passenger,
    Saved(native_persistence::nbt::Tag),
}

/// One runtime entity visited by Java's addFreshEntityWithPassengers.
#[derive(Clone)]
pub struct GeneratedEntityAddition {
    pub block_position: [i32; 3],
    pub record: GeneratedEntityRecord,
}

fn stage_generated_entity(
    world: &native_world::loaded::World,
    records: &mut Arc<
        BTreeMap<native_world::loaded::ChunkPos, Arc<Vec<native_persistence::nbt::Tag>>>,
    >,
    addition: GeneratedEntityAddition,
) -> Result<()> {
    let [x, _, z] = addition.block_position;
    let target = native_world::loaded::ChunkPos {
        x: x.div_euclid(16),
        z: z.div_euclid(16),
    };
    let chunk = world
        .chunks
        .get(&target)
        .context("generated entity destination chunk is missing")?;
    ensure!(
        chunk.position == target && !world.missing_chunks.contains(&target),
        "generated entity destination chunk is incomplete"
    );
    let status = chunk
        .status
        .as_deref()
        .and_then(schedule::GenerationStage::from_id)
        .context("generated entity destination status is unknown")?;
    // A FULL status alone does not prove whether Java supplied a ProtoChunk
    // or a LevelChunk. The latter ignores addEntity and must be handled only
    // by a caller holding explicit conversion evidence.
    ensure!(
        status < schedule::GenerationStage::Full,
        "generated entity destination needs LevelChunk reconciliation"
    );
    if let GeneratedEntityRecord::Saved(data) = addition.record {
        ensure!(
            matches!(data, native_persistence::nbt::Tag::Compound(_)),
            "generated entity data must be a compound"
        );
        native_persistence::nbt::write(&native_persistence::nbt::NamedTag {
            name: "".into(),
            value: data.clone(),
        })?;
        Arc::make_mut(Arc::make_mut(records).entry(target).or_default()).push(data);
    }
    Ok(())
}

/// A complete BIOMES-stage chunk in Z, X, Y order, independent of rendering.
/// Cells share a palette; the expanded public view is materialized on demand.
pub struct QuartBiomeChunk {
    chunk: [i32; 2],
    seed: i64,
    min_y: i32,
    height: i32,
    palette: Vec<ResourceId>,
    indices: Vec<usize>,
    expanded: OnceLock<Vec<ResourceId>>,
}

/// A terrain-stage result ready for the remaining generation stages. The
/// embedded chunk is deliberately not marked FULL or safe for world saving.
pub struct MaterializedTerrain {
    world: native_world::loaded::World,
    position: native_world::loaded::ChunkPos,
    seed: i64,
    min_y: i32,
    height: i32,
    postprocessing: Arc<[bool]>,
    noise_postprocessing: Option<Arc<native_core::postprocessing::PostProcessing>>,
    surface_postprocessing: Option<Arc<native_core::postprocessing::PostProcessing>>,
    carver_postprocessing: Option<Arc<native_core::postprocessing::PostProcessing>>,
}

/// A collection of intermediate generated chunks sharing one world registry.
/// Individual feature attempts may have modified these terrain-stage chunks;
/// they are not ready for play or saving.
#[derive(Clone)]
pub struct CarvedTerrainWorld {
    world: Arc<native_world::loaded::World>,
    seed: i64,
    min_y: i32,
    height: i32,
    // Completed only when every selected feature has been processed with
    // structures disabled; lighting and later generation are still pending.
    completed_decoration: std::collections::BTreeSet<native_world::loaded::ChunkPos>,
    // Once light has been published, clearing chunk arrays cannot recreate the
    // fresh engine's earlier allocation and propagation history.
    has_published_light: bool,
    // FULL chunks in a detached feature input use LevelChunk write semantics.
    // This does not by itself reconcile their live side effects.
    converted_feature_chunks: Arc<BTreeSet<native_world::loaded::ChunkPos>>,
    // Captured only for detached work that may later be reconciled.
    feature_write_journal: Option<FeatureWriteJournal>,
    // Converted chunks keep their live tick containers during later features.
    feature_tick_context: Option<Arc<FeatureTickContext>>,
    // Converted block entities are copied on first mutation by a feature.
    feature_block_entities: Option<Arc<FeatureBlockEntities>>,
    // Direct feature section writes do not update Java's primed heightmap.
    ore_ocean_floor_heights: BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>>,
    feature_world_surface_heights: BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>>,
    final_heightmaps: BTreeMap<native_world::loaded::ChunkPos, Arc<ore::FinalHeightmaps>>,
    postprocessing: BTreeMap<native_world::loaded::ChunkPos, Arc<[bool]>>,
    noise_postprocessing:
        BTreeMap<native_world::loaded::ChunkPos, Arc<native_core::postprocessing::PostProcessing>>,
    surface_postprocessing:
        BTreeMap<native_world::loaded::ChunkPos, Arc<native_core::postprocessing::PostProcessing>>,
    carver_postprocessing:
        BTreeMap<native_world::loaded::ChunkPos, Arc<native_core::postprocessing::PostProcessing>>,
    feature_postprocessing:
        BTreeMap<native_world::loaded::ChunkPos, Arc<native_core::postprocessing::PostProcessing>>,
    generated_bee_nests: Arc<BTreeMap<[i32; 3], GeneratedBeeNest>>,
    generated_monster_entities: Arc<BTreeMap<[i32; 3], Option<GeneratedMonsterRoomEntity>>>,
    generated_entity_order:
        BTreeMap<native_world::loaded::ChunkPos, Arc<entity_order::LivePositions>>,
    generated_pending_order:
        BTreeMap<native_world::loaded::ChunkPos, Arc<entity_order::PendingPositions>>,
    generated_entities:
        Arc<BTreeMap<native_world::loaded::ChunkPos, Arc<Vec<native_persistence::nbt::Tag>>>>,
    generated_poi_changes: Arc<
        BTreeMap<native_world::loaded::ChunkPos, Arc<Vec<native_persistence::poi::PoiBlockChange>>>,
    >,
}

/// The two lazily primed heightmaps used by generation features.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorldgenHeightmapKind {
    WorldSurface,
    OceanFloor,
}

/// How a feature changed a block. Direct section writes bypass LevelChunk's
/// heightmap, POI and block-entity handling; chunk writes do not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapturedFeatureWriteKind {
    DirectSection,
    ChunkSetBlock,
}

/// One actual block transition, ordered within the detached feature input.
/// State IDs belong to that input's world registry. This is not an exhaustive
/// list of feature side effects or permission to publish the result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedFeatureBlockWrite {
    pub position: [i32; 3],
    pub before: native_world::loaded::BlockStateId,
    pub after: native_world::loaded::BlockStateId,
    pub kind: CapturedFeatureWriteKind,
    pub converted: bool,
}

#[derive(Clone, Default)]
struct FeatureWriteJournal {
    last: Option<Arc<FeatureWriteSegment>>,
    len: usize,
}

#[derive(Clone)]
struct FeatureTickContext {
    ticks: chunk_ticks::RegionTicks,
    fast_lava: Option<bool>,
}

#[derive(Clone)]
struct FeatureBlockEntities {
    chunks:
        BTreeMap<native_world::loaded::ChunkPos, Arc<postprocessing_world::ConvertedBlockEntities>>,
    // Unclassified FULL writes are tracked compactly by chunk section.
    unknown: BTreeMap<(native_world::loaded::ChunkPos, i32), Arc<[u64; 64]>>,
    // Other entity lookups can consume pending NBT after an unclassified write.
    pending_unknown: BTreeMap<(native_world::loaded::ChunkPos, i32), Arc<[u64; 64]>>,
}

impl FeatureBlockEntities {
    fn unknown_location(pos: [i32; 3]) -> ((native_world::loaded::ChunkPos, i32), usize, u64) {
        let chunk = native_world::loaded::ChunkPos {
            x: pos[0].div_euclid(16),
            z: pos[2].div_euclid(16),
        };
        let index = pos[0].rem_euclid(16) as usize
            + pos[2].rem_euclid(16) as usize * 16
            + pos[1].rem_euclid(16) as usize * 256;
        (
            (chunk, pos[1].div_euclid(16)),
            index / 64,
            1u64 << (index % 64),
        )
    }

    fn is_unknown(&self, pos: [i32; 3]) -> bool {
        let (key, word, bit) = Self::unknown_location(pos);
        self.unknown
            .get(&key)
            .is_some_and(|bits| bits[word] & bit != 0)
    }

    fn is_pending_unknown(&self, pos: [i32; 3]) -> bool {
        let (key, word, bit) = Self::unknown_location(pos);
        self.pending_unknown
            .get(&key)
            .is_some_and(|bits| bits[word] & bit != 0)
    }

    fn mark_unknown(&mut self, pos: [i32; 3]) {
        let (key, word, bit) = Self::unknown_location(pos);
        Arc::make_mut(self.unknown.entry(key).or_insert_with(|| Arc::new([0; 64])))[word] |= bit;
        Arc::make_mut(
            self.pending_unknown
                .entry(key)
                .or_insert_with(|| Arc::new([0; 64])),
        )[word] |= bit;
    }

    fn clear_unknown(&mut self, pos: [i32; 3]) {
        let (key, word, bit) = Self::unknown_location(pos);
        if let Some(bits) = self.unknown.get_mut(&key) {
            Arc::make_mut(bits)[word] &= !bit;
        }
    }
}

struct FeatureWriteSegment {
    previous: Option<Arc<FeatureWriteSegment>>,
    writes: Box<[CapturedFeatureBlockWrite]>,
}

impl Drop for FeatureWriteSegment {
    fn drop(&mut self) {
        // Long chains may be uniquely owned when a private draft is dropped.
        // Unlink them iteratively instead of recursively dropping every Arc.
        let mut previous = self.previous.take();
        while let Some(segment) = previous {
            match Arc::try_unwrap(segment) {
                Ok(mut segment) => previous = segment.previous.take(),
                Err(_) => break,
            }
        }
    }
}

impl FeatureWriteJournal {
    fn append(&self, writes: Vec<CapturedFeatureBlockWrite>) -> Result<Self> {
        if writes.is_empty() {
            return Ok(self.clone());
        }
        let len = self
            .len
            .checked_add(writes.len())
            .context("feature write history overflow")?;
        Ok(Self {
            last: Some(Arc::new(FeatureWriteSegment {
                previous: self.last.clone(),
                writes: writes.into_boxed_slice(),
            })),
            len,
        })
    }

    fn writes(&self) -> Vec<CapturedFeatureBlockWrite> {
        let mut segments = Vec::new();
        let mut current = self.last.as_deref();
        while let Some(segment) = current {
            segments.push(&*segment.writes);
            current = segment.previous.as_deref();
        }
        let mut writes = Vec::with_capacity(self.len);
        for segment in segments.into_iter().rev() {
            writes.extend_from_slice(segment);
        }
        writes
    }
}

/// Registration history for a newly created generation light engine. The
/// scheduler must route every INITIALIZE_LIGHT registration through this
/// tracker. Supported block checks are modeled as drained before activation;
/// other light-engine work requires a different tracker.
pub struct FreshGenerationLightTracker {
    dimension: String,
    seed: i64,
    min_y: i32,
    height: i32,
    has_skylight: bool,
    registered: BTreeMap<native_world::loaded::ChunkPos, Arc<native_world::loaded::Chunk>>,
    data_sections: BTreeSet<(native_world::loaded::ChunkPos, i32)>,
    allocated: BTreeMap<native_world::loaded::ChunkPos, BTreeSet<i32>>,
    sky_sources: BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>>,
    checked_blocks: BTreeSet<String>,
    zero_layer: Arc<[u8; native_world::loaded::LIGHT_BYTES]>,
}

/// A transactional update of registered data sections and their allocation
/// halos. Counts are derived only for affected sections, so the usual
/// addition-only path does not rescan a large generation batch.
struct GenerationSectionPlan {
    sections: BTreeMap<(native_world::loaded::ChunkPos, i32), bool>,
    allocated: BTreeMap<(native_world::loaded::ChunkPos, i32), bool>,
}

/// Determine section emptiness for a registered block. Non-air schema details
/// are intentionally not inferred here; malformed air states remain unknown.
pub fn generated_state_is_air(
    registry: &native_resources::block_registry::GeneratedBlockRegistry,
    state: &native_world::loaded::BlockState,
) -> Option<bool> {
    if !registry.is_registered(&state.name) {
        return None;
    }
    let air = matches!(
        state.name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    );
    if air && !state.properties.is_empty() {
        return None;
    }
    Some(air)
}

impl FreshGenerationLightTracker {
    fn plan_section_statuses(
        &self,
        statuses: &[(native_world::loaded::ChunkPos, i32, bool)],
    ) -> Result<GenerationSectionPlan> {
        use native_world::loaded::ChunkPos;
        let mut sections = BTreeMap::new();
        let mut affected = BTreeSet::new();
        let mut has_removal = false;
        for &(position, y, nonempty) in statuses {
            ensure!(
                self.registered.contains_key(&position),
                "section status belongs to an unregistered chunk"
            );
            ensure!(
                (-2_097_151..=2_097_150).contains(&position.x)
                    && (-2_097_151..=2_097_150).contains(&position.z)
                    && (-524_287..=524_286).contains(&y),
                "section status is out of range"
            );
            let key = (position, y);
            let before = sections
                .get(&key)
                .copied()
                .unwrap_or_else(|| self.data_sections.contains(&key));
            ensure!(before != nonempty, "section status history differs");
            sections.insert(key, nonempty);
            has_removal |= !nonempty;
            for dz in -1..=1 {
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        affected.insert((
                            ChunkPos {
                                x: position.x + dx,
                                z: position.z + dz,
                            },
                            y + dy,
                        ));
                    }
                }
            }
        }
        let mut allocated = BTreeMap::new();
        for (position, y) in affected {
            let remains = !has_removal
                || (-1..=1).any(|dz| {
                    (-1..=1).any(|dx| {
                        (-1..=1).any(|dy| {
                            let key = (
                                ChunkPos {
                                    x: position.x + dx,
                                    z: position.z + dz,
                                },
                                y + dy,
                            );
                            sections
                                .get(&key)
                                .copied()
                                .unwrap_or_else(|| self.data_sections.contains(&key))
                        })
                    })
                });
            allocated.insert((position, y), remains);
        }
        Ok(GenerationSectionPlan {
            sections,
            allocated,
        })
    }

    fn apply_section_plan(&mut self, plan: GenerationSectionPlan) {
        for (section, nonempty) in plan.sections {
            if nonempty {
                self.data_sections.insert(section);
            } else {
                self.data_sections.remove(&section);
            }
        }
        for ((position, y), allocated) in plan.allocated {
            if allocated {
                self.allocated.entry(position).or_default().insert(y);
            } else if let Some(sections) = self.allocated.get_mut(&position) {
                sections.remove(&y);
                if sections.is_empty() {
                    self.allocated.remove(&position);
                }
            }
        }
    }

    /// Start only when the associated Java-equivalent engine is freshly empty.
    pub fn new(terrain: &CarvedTerrainWorld, has_skylight: bool) -> Result<Self> {
        ensure!(!terrain.has_published_light, "light was already published");
        ensure!(
            terrain
                .world
                .chunks
                .values()
                .all(|c| !c.block_light_correct),
            "fresh engine cannot contain propagated chunks"
        );
        Ok(Self {
            dimension: terrain.world.dimension.clone(),
            seed: terrain.seed,
            min_y: terrain.min_y,
            height: terrain.height,
            has_skylight,
            registered: BTreeMap::new(),
            data_sections: BTreeSet::new(),
            allocated: BTreeMap::new(),
            sky_sources: BTreeMap::new(),
            checked_blocks: BTreeSet::new(),
            zero_layer: Arc::new([0; native_world::loaded::LIGHT_BYTES]),
        })
    }

    fn validate_terrain(&self, terrain: &CarvedTerrainWorld) -> Result<()> {
        ensure!(!terrain.has_published_light, "light was already published");
        ensure!(
            self.dimension == terrain.world.dimension
                && self.seed == terrain.seed
                && self.min_y == terrain.min_y
                && self.height == terrain.height,
            "light tracker belongs to different terrain"
        );
        ensure!(
            self.registered
                .keys()
                .all(|pos| terrain.completed_decoration.contains(pos)),
            "registered light chunk has not completed features"
        );
        self.validate_world(&terrain.world)
    }

    fn validate_world(&self, world: &native_world::loaded::World) -> Result<()> {
        ensure!(
            world
                .chunks
                .values()
                .all(|chunk| !chunk.block_light_correct),
            "fresh light engine has propagated chunks"
        );
        for (pos, original) in &self.registered {
            let Some(current) = world.chunks.get(pos) else {
                bail!("registered light chunk has changed: {pos:?} is missing");
            };
            if !Arc::ptr_eq(current, original) {
                for (y, before) in &original.sections {
                    let Some(after) = current.sections.get(y) else {
                        bail!("registered light chunk has changed: {pos:?} section {y} is missing");
                    };
                    if let (Some(before), Some(after)) = (&before.blocks, &after.blocks) {
                        if let Some(index) =
                            before.iter().zip(after.iter()).position(|(a, b)| a != b)
                        {
                            let position = [
                                pos.x * 16 + (index % 16) as i32,
                                i32::from(*y) * 16 + (index / 256) as i32,
                                pos.z * 16 + ((index / 16) % 16) as i32,
                            ];
                            bail!(
                                "registered light chunk has changed: {position:?}: {:?} -> {:?}",
                                world.state(before[index]),
                                world.state(after[index])
                            );
                        }
                    }
                }
                bail!("registered light chunk has changed: {pos:?} has no differing block found");
            }
        }
        Ok(())
    }

    /// Register the completed chunk in the same order as the light engine.
    pub fn register_chunk(
        &mut self,
        terrain: &CarvedTerrainWorld,
        pos: native_world::loaded::ChunkPos,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<()> {
        self.validate_terrain(terrain)?;
        ensure!(
            !self.registered.contains_key(&pos),
            "light chunk is already registered"
        );
        ensure!(
            terrain.completed_decoration.contains(&pos),
            "light initialization requires completed features"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        native_world::block_light::LightBounds::new(self.min_y, max_y)
            .context("unsupported light height")?;
        let mut checked = BTreeSet::new();
        let statuses = native_world::generation_light::initialized_nonempty_sections(
            &terrain.world,
            self.min_y.div_euclid(16)..max_y.div_euclid(16),
            [pos],
            |state| {
                let air = generated_state_is_air(registry, state)?;
                checked.insert(state.name.clone());
                Some(air)
            },
        )
        .context("registered light sections are missing or unsupported")?;
        // Validate packed section coordinates before modifying the tracker.
        native_world::generation_light::VisibleLightSnapshot::fresh_after_section_updates(
            true,
            self.has_skylight,
            statuses.iter().copied(),
            [],
        )
        .context("registered light section is out of range")?;
        let chunk = terrain
            .world
            .chunks
            .get(&pos)
            .context("light chunk is missing")?;
        self.data_sections.extend(statuses.iter().copied());
        for (position, y) in statuses {
            for dz in -1..=1 {
                for dx in -1..=1 {
                    let neighbor = native_world::loaded::ChunkPos {
                        x: position.x + dx,
                        z: position.z + dz,
                    };
                    self.allocated
                        .entry(neighbor)
                        .or_default()
                        .extend(y - 1..=y + 1);
                }
            }
        }
        self.checked_blocks.extend(checked);
        self.registered.insert(pos, Arc::clone(chunk));
        Ok(())
    }

    /// Complete the fresh INITIALIZE_LIGHT inputs for one chunk. Source
    /// heights are computed before registering so a failure leaves no partial
    /// registration behind, including in dimensions without sky light.
    pub fn initialize_chunk(
        &mut self,
        terrain: &CarvedTerrainWorld,
        pos: native_world::loaded::ChunkPos,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<()> {
        self.validate_terrain(terrain)?;
        ensure!(
            !self.registered.contains_key(&pos),
            "light chunk is already registered"
        );
        ensure!(
            terrain.completed_decoration.contains(&pos),
            "light initialization requires completed features"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = native_world::block_light::LightBounds::new(self.min_y, max_y)
            .context("unsupported light height")?;
        let sources =
            native_world::sky_light::generated_chunk_sky_sources(&terrain.world, bounds, pos)
                .with_context(|| {
                    format!(
                        "generated sky sources are incomplete or unsupported: {}",
                        native_world::sky_light::generated_chunk_sky_issue(
                            &terrain.world,
                            bounds,
                            pos
                        )
                    )
                })?;
        self.register_chunk(terrain, pos, registry)?;
        self.sky_sources.insert(pos, Arc::from(sources));
        Ok(())
    }

    /// Complete source heights for a chunk whose section status was already
    /// registered in this fresh-engine revision and has not changed.
    pub fn initialize_registered_sources(
        &mut self,
        terrain: &CarvedTerrainWorld,
        pos: native_world::loaded::ChunkPos,
    ) -> Result<()> {
        self.validate_terrain(terrain)?;
        ensure!(
            self.registered.contains_key(&pos),
            "light chunk is not registered"
        );
        ensure!(
            !self.sky_sources.contains_key(&pos),
            "sky sources already initialized"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = native_world::block_light::LightBounds::new(self.min_y, max_y)
            .context("unsupported light height")?;
        let sources =
            native_world::sky_light::generated_chunk_sky_sources(&terrain.world, bounds, pos)
                .with_context(|| {
                    format!(
                        "generated sky sources are incomplete or unsupported: {}",
                        native_world::sky_light::generated_chunk_sky_issue(
                            &terrain.world,
                            bounds,
                            pos
                        )
                    )
                })?;
        self.sky_sources.insert(pos, Arc::from(sources));
        Ok(())
    }

    /// Return source heights while registered generation data matches this
    /// tracked revision. The array uses X + 16 * Z within the chunk.
    pub fn sky_sources(
        &self,
        terrain: &CarvedTerrainWorld,
        pos: native_world::loaded::ChunkPos,
    ) -> Result<Arc<[i32; 256]>> {
        self.validate_terrain(terrain)?;
        self.sky_sources
            .get(&pos)
            .cloned()
            .context("sky sources were not initialized")
    }

    /// Calculate block-light values for a hypothetical sequence of activated
    /// chunks, starting from this fresh engine revision. This does not advance
    /// the engine, apply sky light, or publish any arrays.
    pub fn calculate_block_light_for_active_chunks(
        &self,
        terrain: &CarvedTerrainWorld,
        center: native_world::loaded::ChunkPos,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLayers> {
        self.calculate_block_light_in_world(terrain, &terrain.world, center, active, registry)
    }

    fn calculate_block_light_in_world(
        &self,
        terrain: &CarvedTerrainWorld,
        light_world: &native_world::loaded::World,
        center: native_world::loaded::ChunkPos,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLayers> {
        ensure!(
            active.iter().all(|pos| self.registered.contains_key(pos)),
            "active light chunk was not registered"
        );
        let mut covered = BTreeSet::new();
        for dz in -1i32..=1 {
            for dx in -1i32..=1 {
                covered.insert(native_world::loaded::ChunkPos {
                    x: center.x.checked_add(dx).context("light X overflow")?,
                    z: center.z.checked_add(dz).context("light Z overflow")?,
                });
            }
        }
        let storage = self.snapshot(terrain, covered, registry)?;
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = native_world::block_light::LightBounds::new(self.min_y, max_y)
            .context("unsupported light height")?;
        native_world::generation_block_light::generated_block_light_from_active_chunks(
            light_world,
            bounds,
            center,
            active,
            &storage,
        )
        .with_context(|| {
            format!(
                "active generated block-light inputs are incomplete or unsupported: {}",
                native_world::generation_block_light::generated_block_light_issue(
                    light_world,
                    bounds,
                    center,
                    &storage
                )
            )
        })
    }

    /// Preview sky light for activated chunks in a fresh engine. Registered
    /// chunks without initialized sources and unregistered chunks are
    /// assumed to retain their never-updated default sky-source heightmap.
    pub fn calculate_sky_light_for_active_chunks(
        &self,
        terrain: &CarvedTerrainWorld,
        center: native_world::loaded::ChunkPos,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLayers> {
        self.calculate_sky_light_in_world(terrain, &terrain.world, center, active, registry)
    }

    fn calculate_sky_light_in_world(
        &self,
        terrain: &CarvedTerrainWorld,
        light_world: &native_world::loaded::World,
        center: native_world::loaded::ChunkPos,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLayers> {
        ensure!(self.has_skylight, "dimension has no sky-light engine");
        ensure!(
            active.iter().all(|pos| self.sky_sources.contains_key(pos)),
            "active sky-light chunk was not initialized"
        );
        let mut covered = BTreeSet::new();
        for dz in -1i32..=1 {
            for dx in -1i32..=1 {
                let pos = native_world::loaded::ChunkPos {
                    x: center.x.checked_add(dx).context("light X overflow")?,
                    z: center.z.checked_add(dz).context("light Z overflow")?,
                };
                covered.insert(pos);
            }
        }
        let storage = self.snapshot(terrain, covered, registry)?;
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = native_world::block_light::LightBounds::new(self.min_y, max_y)
            .context("unsupported light height")?;
        let registered = self.registered.keys().copied().collect();
        let initialized = self.sky_sources.keys().copied().collect();
        native_world::generation_sky_light::generated_sky_light_with_initialization_history(
            light_world,
            bounds,
            center,
            active,
            &storage,
            &registered,
            &initialized,
        )
        .context("active generated sky-light inputs are incomplete or unsupported")
    }

    /// Capture one immutable engine revision. Registered-chunk edits outside
    /// the explicitly tracked generation path invalidate this tracker.
    pub fn snapshot(
        &self,
        terrain: &CarvedTerrainWorld,
        covered_columns: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        self.validate_terrain(terrain)?;
        ensure!(
            self.checked_blocks
                .iter()
                .all(|name| registry.contains(name)),
            "registered block is absent from the registry"
        );
        let mut snapshot =
            native_world::generation_light::VisibleLightSnapshot::new(true, self.has_skylight);
        for pos in covered_columns {
            ensure!(
                (-2_097_152..=2_097_151).contains(&pos.x)
                    && (-2_097_152..=2_097_151).contains(&pos.z),
                "light column is out of range"
            );
            let mut block = native_world::generation_light::VisibleLayers::new();
            let mut sky = native_world::generation_light::VisibleLayers::new();
            if let Some(sections) = self.allocated.get(&pos) {
                for &sy in sections {
                    block.insert(sy, Arc::clone(&self.zero_layer));
                    if self.has_skylight {
                        sky.insert(sy, Arc::clone(&self.zero_layer));
                    }
                }
            }
            snapshot.insert_complete_column(
                pos,
                native_world::generation_light::VisibleLightColumn::new(block, sky),
            );
        }
        Ok(snapshot)
    }
}

/// Generation lighting with monotonically activated source chunks. Most
/// columns are calculated from the activation inputs; tracked inactive tree
/// and cave-vine checks preserve their updated columns instead. Activations
/// overlapping that history use incremental propagation. Restored light and
/// live-world edits are not supported here.
pub struct StagedGenerationLightEngine {
    fresh: FreshGenerationLightTracker,
    active: BTreeSet<native_world::loaded::ChunkPos>,
    frozen_world: Option<Arc<native_world::loaded::World>>,
    incremental_columns: BTreeMap<
        native_world::loaded::ChunkPos,
        native_world::generation_light::VisibleLightColumn,
    >,
}

/// A generation engine continuing a fully observed saved/live light revision.
/// Its caller must provide the complete chunk registration history, including
/// registered empty chunks, and source heights from that same drained revision.
/// No pending checks or omitted stream events may precede this tracker.
#[derive(Clone)]
pub struct QueuedGenerationLightEngine {
    dimension: String,
    seed: i64,
    min_y: i32,
    height: i32,
    has_skylight: bool,
    tracker: native_world::generation_light::QueuedSectionLightTracker,
    observed_world: Arc<native_world::loaded::World>,
    registered: BTreeMap<native_world::loaded::ChunkPos, Arc<native_world::loaded::Chunk>>,
    sky_sources: BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>>,
    feature_context: Option<QueuedFeatureLightContext>,
}

/// Section registration and saved-layer history from one drained engine.
#[derive(Clone, Copy)]
pub struct PostprocessingSectionLightContext<'a> {
    pub(super) registered:
        &'a BTreeMap<native_world::loaded::ChunkPos, Arc<native_world::loaded::Chunk>>,
    pub(super) data_sections: &'a BTreeSet<(native_world::loaded::ChunkPos, i32)>,
    pub(super) queued: Option<&'a native_world::generation_light::QueuedSectionLightTracker>,
}

/// Read a detached generation-light revision without inventing missing columns.
/// A view does not prove the live event order or authorize publication.
pub trait CapturedGenerationLightView {
    fn visible_snapshot(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot>;

    fn active_chunks(&self) -> &BTreeSet<native_world::loaded::ChunkPos>;

    fn sky_source_columns(&self) -> &BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>>;

    /// Return complete section and queue history when available.
    fn postprocessing_section_context(&self) -> Option<PostprocessingSectionLightContext<'_>> {
        None
    }
}

/// Keep either fresh generation light or an observed engine, including its
/// queued and retained saved data, through later detached generation stages.
pub enum CapturedGenerationLightEngine {
    Fresh(StagedGenerationLightEngine),
    Observed(QueuedGenerationLightEngine),
}

impl CapturedGenerationLightEngine {
    pub fn snapshot(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        self.visible_snapshot(terrain, covered, registry)
    }
}

impl CapturedGenerationLightView for StagedGenerationLightEngine {
    fn visible_snapshot(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        self.snapshot(terrain, covered, registry)
    }

    fn active_chunks(&self) -> &BTreeSet<native_world::loaded::ChunkPos> {
        &self.active
    }

    fn sky_source_columns(&self) -> &BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>> {
        &self.fresh.sky_sources
    }

    fn postprocessing_section_context(&self) -> Option<PostprocessingSectionLightContext<'_>> {
        Some(PostprocessingSectionLightContext {
            registered: &self.fresh.registered,
            data_sections: &self.fresh.data_sections,
            queued: None,
        })
    }
}

impl CapturedGenerationLightView for QueuedGenerationLightEngine {
    fn visible_snapshot(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        _registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        self.snapshot(terrain, covered)
    }

    fn active_chunks(&self) -> &BTreeSet<native_world::loaded::ChunkPos> {
        self.tracker.active_chunks()
    }

    fn sky_source_columns(&self) -> &BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>> {
        &self.sky_sources
    }

    fn postprocessing_section_context(&self) -> Option<PostprocessingSectionLightContext<'_>> {
        Some(PostprocessingSectionLightContext {
            registered: &self.registered,
            data_sections: self.tracker.data_sections(),
            queued: Some(&self.tracker),
        })
    }
}

impl CapturedGenerationLightView for CapturedGenerationLightEngine {
    fn visible_snapshot(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        match self {
            Self::Fresh(engine) => engine.visible_snapshot(terrain, covered, registry),
            Self::Observed(engine) => engine.visible_snapshot(terrain, covered, registry),
        }
    }

    fn active_chunks(&self) -> &BTreeSet<native_world::loaded::ChunkPos> {
        match self {
            Self::Fresh(engine) => engine.active_chunks(),
            Self::Observed(engine) => engine.active_chunks(),
        }
    }

    fn sky_source_columns(&self) -> &BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>> {
        match self {
            Self::Fresh(engine) => engine.sky_source_columns(),
            Self::Observed(engine) => engine.sky_source_columns(),
        }
    }

    fn postprocessing_section_context(&self) -> Option<PostprocessingSectionLightContext<'_>> {
        match self {
            Self::Fresh(engine) => engine.postprocessing_section_context(),
            Self::Observed(engine) => engine.postprocessing_section_context(),
        }
    }
}

#[derive(Clone)]
struct QueuedFeatureLightContext {
    generation_world: Arc<native_world::loaded::World>,
    auxiliary: BTreeSet<native_world::loaded::ChunkPos>,
    unlit_arrivals: BTreeSet<native_world::loaded::ChunkPos>,
}

/// Drain boundaries observed while loading saved light and registering the
/// chunk's nonempty sections. The activation callback is drained afterwards.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SavedLightLoadOrder {
    SeparateDrains,
    SameDrain,
}

impl QueuedGenerationLightEngine {
    /// Copy only requested visible columns from the same observed terrain.
    /// Queued layers and retained data remain in this engine for later work.
    pub fn snapshot(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        self.verify_terrain(terrain)?;
        let source = self.tracker.snapshot();
        let mut result = native_world::generation_light::VisibleLightSnapshot::new(
            source.has_block_channel(),
            source.has_sky_channel(),
        );
        for position in covered {
            let column = source
                .complete_column(position)
                .context("observed light column is unavailable")?;
            result.insert_complete_column(position, column);
        }
        Ok(result)
    }

    /// Bind a fully observed revision using the active generated block registry.
    pub fn new_with_registry(
        terrain: &CarvedTerrainWorld,
        tracker: native_world::generation_light::QueuedSectionLightTracker,
        registered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        sky_sources: BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>>,
        has_skylight: bool,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<Self> {
        Self::new(
            terrain,
            tracker,
            registered,
            sky_sources,
            has_skylight,
            |state| generated_state_is_air(registry, state),
        )
    }

    /// Bind an observed light engine to the corresponding terrain revision.
    /// Registered section occupancy is checked; the caller still establishes
    /// the queue, activation, source-height and empty-chunk histories.
    pub fn new(
        terrain: &CarvedTerrainWorld,
        tracker: native_world::generation_light::QueuedSectionLightTracker,
        registered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        sky_sources: BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>>,
        has_skylight: bool,
        is_air: impl FnMut(&native_world::loaded::BlockState) -> Option<bool>,
    ) -> Result<Self> {
        let max_y = terrain
            .min_y
            .checked_add(terrain.height)
            .context("light height overflow")?;
        Self::new_from_world(
            Arc::clone(&terrain.world),
            terrain.seed,
            crate::loaded::BuildBounds {
                min_y: terrain.min_y,
                max_y,
            },
            tracker,
            registered,
            sky_sources,
            has_skylight,
            is_air,
        )
    }

    /// Bind an observed engine to a saved or live session snapshot. The
    /// caller must establish its complete load, edit and drain history.
    pub fn new_from_world(
        world: Arc<native_world::loaded::World>,
        seed: i64,
        bounds: crate::loaded::BuildBounds,
        tracker: native_world::generation_light::QueuedSectionLightTracker,
        registered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        sky_sources: BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>>,
        has_skylight: bool,
        is_air: impl FnMut(&native_world::loaded::BlockState) -> Option<bool>,
    ) -> Result<Self> {
        use native_world::{
            block_light::LightBounds, generation_light::initialized_nonempty_sections,
        };

        ensure!(
            tracker.snapshot().has_block_channel()
                && tracker.snapshot().has_sky_channel() == has_skylight,
            "light channels differ from dimension"
        );
        let height = bounds
            .max_y
            .checked_sub(bounds.min_y)
            .context("light height overflow")?;
        LightBounds::new(bounds.min_y, bounds.max_y).context("unsupported light height")?;
        let mut chunks = BTreeMap::new();
        for position in registered {
            let chunk = world
                .chunks
                .get(&position)
                .context("registered light chunk is missing")?;
            ensure!(
                chunk.position == position,
                "registered light chunk position differs"
            );
            ensure!(
                tracker.snapshot().complete_column(position).is_some(),
                "registered light column is unavailable"
            );
            ensure!(
                chunks.insert(position, Arc::clone(chunk)).is_none(),
                "duplicate light chunk registration"
            );
        }
        ensure!(
            tracker
                .active_chunks()
                .iter()
                .all(|pos| chunks.contains_key(pos)),
            "active light chunk is not registered"
        );
        let sections = initialized_nonempty_sections(
            &world,
            bounds.min_y.div_euclid(16)..bounds.max_y.div_euclid(16),
            chunks.keys().copied(),
            is_air,
        )
        .context("registered light sections are incomplete or unsupported")?;
        ensure!(
            sections.into_iter().collect::<BTreeSet<_>>() == *tracker.data_sections(),
            "registered light section history differs"
        );
        ensure!(
            sky_sources.keys().all(|pos| chunks.contains_key(pos)),
            "sky source chunk is not registered"
        );
        ensure!(
            !has_skylight || sky_sources.len() == chunks.len(),
            "registered sky source history is incomplete"
        );
        ensure!(
            sky_sources
                .values()
                .all(|heights| heights.iter().all(|&height| {
                    height == native_world::sky_light::UNBOUNDED_SKY_SOURCE
                        || (bounds.min_y..=bounds.max_y).contains(&height)
                })),
            "sky source height is invalid"
        );
        Ok(Self {
            dimension: world.dimension.clone(),
            seed,
            min_y: bounds.min_y,
            height,
            has_skylight,
            tracker,
            observed_world: world,
            registered: chunks,
            sky_sources,
            feature_context: None,
        })
    }

    /// Start before any chunk has entered this light engine. Chunk loads must
    /// then be delivered in their real order and at their real drain boundaries.
    pub fn fresh_from_world(
        world: Arc<native_world::loaded::World>,
        seed: i64,
        bounds: crate::loaded::BuildBounds,
        has_skylight: bool,
    ) -> Result<Self> {
        ensure!(
            world.chunks.is_empty(),
            "fresh light world already contains chunks"
        );
        let tracker = native_world::generation_light::QueuedSectionLightTracker::fresh(
            true,
            has_skylight,
            [],
        )
        .context("cannot initialize a fresh light engine")?;
        Self::new_from_world(
            world,
            seed,
            bounds,
            tracker,
            [],
            BTreeMap::new(),
            has_skylight,
            |_| None,
        )
    }

    /// Reconstruct an initial saved-world engine from a complete, explicitly
    /// ordered list of chunk arrivals. The caller must establish that this is
    /// the actual load and drain order; equal final chunks alone do not prove
    /// the engine history. `check` permits cancellation between arrivals.
    pub fn from_saved_load_sequence(
        world: Arc<native_world::loaded::World>,
        seed: i64,
        bounds: crate::loaded::BuildBounds,
        has_skylight: bool,
        loads: &[(native_world::loaded::ChunkPos, SavedLightLoadOrder)],
        mut is_air: impl FnMut(&native_world::loaded::BlockState) -> Option<bool>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Self> {
        let mut seen = BTreeSet::new();
        ensure!(
            loads.len() == world.chunks.len()
                && loads.iter().all(|(pos, _)| world.chunks.contains_key(pos)
                    && !world.missing_chunks.contains(pos)
                    && seen.insert(*pos)),
            "saved light load sequence does not cover the initial world exactly"
        );
        check()?;
        let mut initial = world.as_ref().clone();
        initial.chunks.clear();
        let mut current = Arc::new(initial);
        let mut engine = Self::fresh_from_world(Arc::clone(&current), seed, bounds, has_skylight)?;
        for &(position, order) in loads {
            check()?;
            let chunk = world
                .chunks
                .get(&position)
                .context("saved light chunk missing")?;
            let next = Arc::make_mut(&mut current);
            next.chunks.insert(position, Arc::clone(chunk));
            next.missing_chunks.remove(&position);
            engine
                .load_saved_world_chunk(&current, position, order, &mut is_air)
                .with_context(|| {
                    format!(
                        "cannot restore saved light at {},{}",
                        position.x, position.z
                    )
                })?;
        }
        check()?;
        engine.verify_complete_saved_world(&world)?;
        Ok(engine)
    }

    pub fn tracker(&self) -> &native_world::generation_light::QueuedSectionLightTracker {
        &self.tracker
    }

    /// Whether the observed engine still owns this chunk's registration.
    pub fn is_registered(&self, position: native_world::loaded::ChunkPos) -> bool {
        self.registered.contains_key(&position)
    }

    /// Registrations and source heights at the same drained engine revision.
    pub fn registered_positions(
        &self,
    ) -> impl Iterator<Item = native_world::loaded::ChunkPos> + '_ {
        self.registered.keys().copied()
    }

    pub fn sky_sources(&self) -> &BTreeMap<native_world::loaded::ChunkPos, Arc<[i32; 256]>> {
        &self.sky_sources
    }

    /// Check the sorted, unique auxiliary saved-light inputs without allocating.
    pub fn has_feature_light_context(
        &self,
        auxiliary: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
    ) -> bool {
        self.feature_context
            .as_ref()
            .is_some_and(|context| context.auxiliary.iter().copied().eq(auxiliary))
    }

    /// Auxiliary chunks came from the observed saved world and are not
    /// generation results, even when the schedule also mentions their position.
    pub fn is_feature_light_auxiliary(&self, position: native_world::loaded::ChunkPos) -> bool {
        self.feature_context
            .as_ref()
            .is_some_and(|context| context.auxiliary.contains(&position))
    }

    /// Check that the terrain still matches every registered light input.
    pub fn verify_terrain(&self, terrain: &CarvedTerrainWorld) -> Result<()> {
        self.validate_terrain(terrain)
    }

    fn validate_terrain(&self, terrain: &CarvedTerrainWorld) -> Result<()> {
        self.validate_terrain_with_arrival(terrain, None)
    }

    fn validate_terrain_with_arrival(
        &self,
        terrain: &CarvedTerrainWorld,
        arriving: Option<native_world::loaded::ChunkPos>,
    ) -> Result<()> {
        ensure!(
            terrain.seed == self.seed
                && terrain.min_y == self.min_y
                && terrain.height == self.height
                && terrain.world.dimension == self.dimension,
            "light terrain differs"
        );
        self.validate_world_transition(&terrain.world, arriving, None)
    }

    /// Check a live snapshot without requiring a generation-stage wrapper.
    pub fn verify_world(&self, world: &Arc<native_world::loaded::World>) -> Result<()> {
        self.validate_world_transition(world, None, None)
    }

    /// A live saved-world revision must include every loaded FULL chunk and
    /// its enabled light sources. This checks coverage, not whether the caller
    /// supplied the real preceding Java load and drain order.
    pub fn verify_complete_saved_world(
        &self,
        world: &Arc<native_world::loaded::World>,
    ) -> Result<()> {
        self.verify_world(world)?;
        ensure!(
            self.registered.len() == world.chunks.len()
                && self.tracker.active_chunks().len() == world.chunks.len(),
            "saved light engine does not cover all loaded chunks"
        );
        for (position, chunk) in &world.chunks {
            ensure!(
                chunk.position == *position
                    && chunk.status.as_deref() == Some("minecraft:full")
                    && chunk.block_light_correct
                    && !world.missing_chunks.contains(position)
                    && self.registered.contains_key(position)
                    && self.tracker.active_chunks().contains(position),
                "saved light engine is incomplete at {position:?}"
            );
        }
        Ok(())
    }

    fn validate_world_transition(
        &self,
        world: &Arc<native_world::loaded::World>,
        arriving: Option<native_world::loaded::ChunkPos>,
        departing: Option<native_world::loaded::ChunkPos>,
    ) -> Result<()> {
        self.validate_world_changes_from(
            &self.observed_world,
            world,
            |position| arriving == Some(position),
            |position| departing == Some(position),
        )
    }

    fn validate_world_changes_from(
        &self,
        previous: &Arc<native_world::loaded::World>,
        world: &Arc<native_world::loaded::World>,
        arriving: impl Fn(native_world::loaded::ChunkPos) -> bool,
        departing: impl Fn(native_world::loaded::ChunkPos) -> bool,
    ) -> Result<()> {
        ensure!(world.dimension == self.dimension, "light world differs");
        ensure!(
            world.state_registry_extends(previous),
            "light block registry changed"
        );
        for (position, before) in &self.registered {
            if departing(*position) {
                ensure!(
                    world
                        .chunks
                        .get(position)
                        .is_none_or(|now| Arc::ptr_eq(before, now)),
                    "departing light chunk changed"
                );
                continue;
            }
            let now = world
                .chunks
                .get(position)
                .context("registered light chunk is missing")?;
            ensure!(
                Arc::ptr_eq(before, now),
                "registered light chunk changed at {position:?}"
            );
        }
        StagedGenerationLightEngine::validate_active_world_parts_with_changes(
            Some(previous),
            self.tracker.active_chunks(),
            self.min_y,
            self.height,
            world,
            true,
            arriving,
            departing,
        )?;
        Ok(())
    }

    /// Unregister a streamed-out chunk at a known, isolated light drain.
    /// Callers must not omit other operations in the same Java task batch.
    pub fn unload_chunk(
        &mut self,
        terrain: &CarvedTerrainWorld,
        position: native_world::loaded::ChunkPos,
    ) -> Result<()> {
        ensure!(
            terrain.seed == self.seed
                && terrain.min_y == self.min_y
                && terrain.height == self.height,
            "light terrain differs"
        );
        self.unload_world_chunk(&terrain.world, &terrain.world, position)
    }

    /// Apply an observed isolated unload and adopt the snapshot after the
    /// chunk leaves. A retained render copy may remain, but it must be the
    /// same chunk; other registrations and active halos must stay unchanged.
    pub fn unload_world_chunk(
        &mut self,
        before: &Arc<native_world::loaded::World>,
        after: &Arc<native_world::loaded::World>,
        position: native_world::loaded::ChunkPos,
    ) -> Result<()> {
        use native_world::{block_light::LightBounds, generation_light::QueuedSectionLightTracker};

        self.verify_world(before)?;
        ensure!(
            self.registered.contains_key(&position),
            "light chunk is not registered"
        );
        self.validate_world_transition(after, None, Some(position))?;
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = LightBounds::new(self.min_y, max_y).context("unsupported light bounds")?;
        let events = QueuedSectionLightTracker::unload_events(position, bounds)
            .context("unloaded light position is out of range")?;
        let mut tracker = self.tracker.clone();
        tracker
            .cover_chunk_halo(position)
            .context("unloaded light halo is out of range")?;
        tracker
            .apply_events(&events)
            .context("unloaded light state is incomplete")?;
        self.tracker = tracker;
        self.observed_world = Arc::clone(after);
        self.registered.remove(&position);
        self.sky_sources.remove(&position);
        Ok(())
    }

    /// Load one saved chunk at the caller-observed drain boundaries. If the
    /// chunk was absent, its arrival may change an active chunk's input halo;
    /// the caller must have observed the arrival and every preceding light
    /// task, with no pending block checks at these drain boundaries. Other
    /// operations in those drains must already be accounted for; all three
    /// steps commit together only after the activation callback has drained.
    /// This does not infer streaming order or authorize a live-world save.
    pub fn load_saved_chunk(
        &mut self,
        terrain: &CarvedTerrainWorld,
        position: native_world::loaded::ChunkPos,
        order: SavedLightLoadOrder,
        is_air: impl FnMut(&native_world::loaded::BlockState) -> Option<bool>,
    ) -> Result<()> {
        ensure!(
            terrain.seed == self.seed
                && terrain.min_y == self.min_y
                && terrain.height == self.height,
            "light terrain differs"
        );
        self.load_saved_world_chunk(&terrain.world, position, order, is_air)
    }

    /// Load a saved chunk into the observed engine from the live world's
    /// corresponding snapshot, preserving the supplied drain ordering.
    pub fn load_saved_world_chunk(
        &mut self,
        world: &Arc<native_world::loaded::World>,
        position: native_world::loaded::ChunkPos,
        order: SavedLightLoadOrder,
        is_air: impl FnMut(&native_world::loaded::BlockState) -> Option<bool>,
    ) -> Result<()> {
        use native_world::{
            block_light::LightBounds,
            generation_light::{QueuedLightEvent, QueuedSectionLightTracker},
        };

        self.validate_world_transition(world, Some(position), None)?;
        ensure!(
            !self.registered.contains_key(&position),
            "saved light chunk is already registered"
        );
        let chunk = world
            .chunks
            .get(&position)
            .context("saved light chunk is missing")?;
        ensure!(
            chunk.position == position
                && chunk.status.as_deref() == Some("minecraft:full")
                && chunk.block_light_correct,
            "saved light chunk is not a light-correct full chunk"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = LightBounds::new(self.min_y, max_y).context("unsupported light bounds")?;
        let saved = QueuedSectionLightTracker::saved_chunk_events(
            world,
            position,
            bounds,
            self.has_skylight,
        )
        .context("saved light data is incomplete or unsupported")?;
        let statuses =
            QueuedSectionLightTracker::initialization_events(world, position, bounds, is_air)
                .context("saved light sections are incomplete or unsupported")?;
        let sources = if self.has_skylight {
            Some(Arc::<[i32; 256]>::from(
                native_world::sky_light::generated_chunk_sky_sources(world, bounds, position)
                    .context("saved sky sources are incomplete or unsupported")?,
            ))
        } else {
            None
        };
        let mut tracker = self.tracker.clone();
        tracker
            .cover_chunk_halo(position)
            .context("saved light halo is out of range")?;
        ensure!(
            !tracker.active_chunks().contains(&position)
                && tracker.has_queued_data(position) == Some(false)
                && !tracker
                    .data_sections()
                    .iter()
                    .any(|(chunk, _)| *chunk == position),
            "saved light chunk already has observed engine state"
        );
        match order {
            SavedLightLoadOrder::SeparateDrains => {
                tracker
                    .apply_events(&saved)
                    .context("saved light queue could not be drained")?;
                tracker
                    .apply_events(&statuses)
                    .context("saved light sections could not be registered")?;
            }
            SavedLightLoadOrder::SameDrain => {
                let mut events = saved;
                events.extend(statuses);
                tracker
                    .apply_events(&events)
                    .context("saved light load could not be drained")?;
            }
        }
        tracker
            .apply_events(&[
                QueuedLightEvent::Enable {
                    position,
                    enabled: true,
                    highest_source_y: sources
                        .as_ref()
                        .map(|heights| *heights.iter().max().expect("256 sky heights")),
                },
                QueuedLightEvent::Retain {
                    position,
                    retain: false,
                },
            ])
            .context("saved light activation could not be drained")?;
        self.tracker = tracker;
        self.observed_world = Arc::clone(world);
        self.registered.insert(position, Arc::clone(chunk));
        if let Some(sources) = sources {
            self.sky_sources.insert(position, sources);
        }
        Ok(())
    }

    /// Load saved light using the frozen generation registry's air states.
    pub fn load_saved_chunk_with_registry(
        &mut self,
        terrain: &CarvedTerrainWorld,
        position: native_world::loaded::ChunkPos,
        order: SavedLightLoadOrder,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<()> {
        self.load_saved_chunk(terrain, position, order, |state| {
            generated_state_is_air(registry, state)
        })
    }

    /// Register a newly generated feature-complete chunk. Saved chunks need
    /// their own load and retain events, as handled by `load_saved_chunk`.
    pub fn initialize_chunk(
        &mut self,
        terrain: &CarvedTerrainWorld,
        position: native_world::loaded::ChunkPos,
        is_air: impl FnMut(&native_world::loaded::BlockState) -> Option<bool>,
    ) -> Result<()> {
        use native_world::{block_light::LightBounds, generation_light::QueuedSectionLightTracker};

        self.validate_terrain(terrain)?;
        ensure!(
            !self.registered.contains_key(&position),
            "light chunk is already registered"
        );
        ensure!(
            terrain.completed_decoration.contains(&position),
            "light initialization requires completed features"
        );
        let chunk = terrain
            .world
            .chunks
            .get(&position)
            .context("generated light chunk is missing")?;
        ensure!(
            chunk.position == position
                && !chunk.block_light_correct
                && chunk
                    .sections
                    .values()
                    .all(|section| section.block_light.is_none() && section.sky_light.is_none()),
            "generated light chunk contains saved lighting"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = LightBounds::new(self.min_y, max_y).context("unsupported light bounds")?;
        let statuses = QueuedSectionLightTracker::initialization_events(
            &terrain.world,
            position,
            bounds,
            is_air,
        )
        .context("generated light sections are incomplete or unsupported")?;
        let sources = if self.has_skylight {
            Some(
                native_world::sky_light::generated_chunk_sky_sources(
                    &terrain.world,
                    bounds,
                    position,
                )
                .context("generated sky sources are incomplete or unsupported")?,
            )
        } else {
            None
        };
        let mut tracker = self.tracker.clone();
        tracker
            .cover_chunk_halo(position)
            .context("generated light halo is out of range")?;
        ensure!(
            !tracker.active_chunks().contains(&position)
                && tracker.has_queued_data(position) == Some(false),
            "generated light chunk still has active or queued state"
        );
        tracker
            .apply_events(&statuses)
            .context("generated light registration is incomplete")?;
        // Java runs these post-update callbacks after the section-status drain.
        // This new chunk has no saved light, so it starts disabled and no
        // longer retains layers from an earlier load of the same column.
        tracker
            .finish_unlit_initialization(position)
            .context("generated light initialization could not release retained data")?;
        self.tracker = tracker;
        self.observed_world = Arc::clone(&terrain.world);
        self.registered.insert(position, Arc::clone(chunk));
        if let Some(sources) = sources {
            self.sky_sources.insert(position, Arc::from(sources));
        }
        Ok(())
    }

    /// Activate one registered generated chunk while preserving saved layers.
    pub fn activate_chunk(
        &mut self,
        terrain: &CarvedTerrainWorld,
        position: native_world::loaded::ChunkPos,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        self.validate_terrain(terrain)?;
        ensure!(
            self.registered.contains_key(&position),
            "light chunk is not registered"
        );
        ensure!(
            !self.tracker.active_chunks().contains(&position),
            "light chunk is already active"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = native_world::block_light::LightBounds::new(self.min_y, max_y)
            .context("unsupported light bounds")?;
        let mut tracker = self.tracker.clone();
        tracker
            .propagate_chunk(&terrain.world, bounds, position, &self.sky_sources)
            .context("generated light activation inputs are incomplete or unsupported")?;
        let column = tracker
            .snapshot()
            .complete_column(position)
            .context("light column is unavailable")?;
        let mut visible =
            native_world::generation_light::VisibleLightSnapshot::new(true, self.has_skylight);
        visible.insert_complete_column(position, column);
        self.tracker = tracker;
        self.observed_world = Arc::clone(&terrain.world);
        Ok(visible)
    }
}

// These worlds share the same append-only state registry lineage. Compare only
// changed sections and cache block-state pairs within each changed chunk.
fn unchanged_chunk_light_behavior(
    before_world: &native_world::loaded::World,
    current_world: &native_world::loaded::World,
    before: &native_world::loaded::Chunk,
    current: &native_world::loaded::Chunk,
    min_y: i32,
    height: i32,
) -> Result<bool> {
    let end = min_y.checked_add(height).context("light height overflow")?;
    let mut compared = BTreeMap::new();
    for y in min_y.div_euclid(16)..end.div_euclid(16) {
        let y = i8::try_from(y).context("light section out of range")?;
        let (Some(a), Some(b)) = (before.sections.get(&y), current.sections.get(&y)) else {
            return Ok(false);
        };
        if Arc::ptr_eq(a, b) {
            continue;
        }
        let (Some(a), Some(b)) = (&a.blocks, &b.blocks) else {
            return Ok(false);
        };
        for (&a, &b) in a.iter().zip(b.iter()) {
            if a == b {
                continue;
            }
            let equal = if let Some(&equal) = compared.get(&(a, b)) {
                equal
            } else {
                let old = before_world.state(a).context("old light state missing")?;
                let new = current_world
                    .state(b)
                    .context("current light state missing")?;
                let equal = native_world::block_light::same_light_behavior(old, new)
                    .context("unsupported light state change")?;
                compared.insert((a, b), equal);
                equal
            };
            if !equal {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Check externally stored layers separately from their block behavior. A
/// continuously observed engine cannot silently accept new saved light bytes.
fn unchanged_chunk_light_storage(
    before: &native_world::loaded::Chunk,
    current: &native_world::loaded::Chunk,
) -> bool {
    if before.block_light_correct != current.block_light_correct {
        return false;
    }
    for (&y, section) in &before.sections {
        let after = current.sections.get(&y);
        if after.is_some_and(|after| Arc::ptr_eq(section, after)) {
            continue;
        }
        if section.block_light.as_deref() != after.and_then(|after| after.block_light.as_deref())
            || section.sky_light.as_deref() != after.and_then(|after| after.sky_light.as_deref())
        {
            return false;
        }
    }
    current.sections.iter().all(|(y, section)| {
        before.sections.contains_key(y)
            || (section.block_light.is_none() && section.sky_light.is_none())
    })
}

impl StagedGenerationLightEngine {
    pub fn new(fresh: FreshGenerationLightTracker) -> Self {
        Self {
            fresh,
            active: BTreeSet::new(),
            frozen_world: None,
            incremental_columns: BTreeMap::new(),
        }
    }

    /// Block writes must not touch registered chunks or the input halo of any
    /// activated chunk. Probe only nearby positions, even for a large batch.
    pub(super) fn allows_writes(
        &self,
        center: native_world::loaded::ChunkPos,
        radius: i64,
    ) -> bool {
        fn any_near(
            center: native_world::loaded::ChunkPos,
            radius: i64,
            contains: impl Fn(&native_world::loaded::ChunkPos) -> bool,
        ) -> bool {
            (-radius..=radius).any(|dz| {
                (-radius..=radius).any(|dx| {
                    let x = i32::try_from(i64::from(center.x) + dx);
                    let z = i32::try_from(i64::from(center.z) + dz);
                    x.ok()
                        .zip(z.ok())
                        .is_some_and(|(x, z)| contains(&native_world::loaded::ChunkPos { x, z }))
                })
            })
        }
        !any_near(center, radius, |pos| {
            self.fresh.registered.contains_key(pos)
        }) && !any_near(center, radius + 1, |pos| self.active.contains(pos))
    }

    fn validate_active_world(&self, world: &native_world::loaded::World) -> Result<()> {
        Self::validate_active_world_parts(
            self.frozen_world.as_ref(),
            &self.active,
            self.fresh.min_y,
            self.fresh.height,
            world,
            false,
        )
    }

    fn validate_active_world_parts(
        frozen: Option<&Arc<native_world::loaded::World>>,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
        min_y: i32,
        height: i32,
        world: &native_world::loaded::World,
        check_stored_light: bool,
    ) -> Result<()> {
        Self::validate_active_world_parts_with_arrival(
            frozen,
            active,
            min_y,
            height,
            world,
            check_stored_light,
            None,
        )
    }

    fn validate_active_world_parts_with_arrival(
        frozen: Option<&Arc<native_world::loaded::World>>,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
        min_y: i32,
        height: i32,
        world: &native_world::loaded::World,
        check_stored_light: bool,
        arriving: Option<native_world::loaded::ChunkPos>,
    ) -> Result<()> {
        Self::validate_active_world_parts_with_transition(
            frozen,
            active,
            min_y,
            height,
            world,
            check_stored_light,
            arriving,
            None,
        )
    }

    fn validate_active_world_parts_with_transition(
        frozen: Option<&Arc<native_world::loaded::World>>,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
        min_y: i32,
        height: i32,
        world: &native_world::loaded::World,
        check_stored_light: bool,
        arriving: Option<native_world::loaded::ChunkPos>,
        departing: Option<native_world::loaded::ChunkPos>,
    ) -> Result<()> {
        Self::validate_active_world_parts_with_changes(
            frozen,
            active,
            min_y,
            height,
            world,
            check_stored_light,
            |position| arriving == Some(position),
            |position| departing == Some(position),
        )
    }

    fn validate_active_world_parts_with_changes(
        frozen: Option<&Arc<native_world::loaded::World>>,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
        min_y: i32,
        height: i32,
        world: &native_world::loaded::World,
        check_stored_light: bool,
        arriving: impl Fn(native_world::loaded::ChunkPos) -> bool,
        departing: impl Fn(native_world::loaded::ChunkPos) -> bool,
    ) -> Result<()> {
        if let Some(frozen) = frozen {
            if !std::ptr::eq(frozen.as_ref(), world) {
                for active in active {
                    for dz in -1i32..=1 {
                        for dx in -1i32..=1 {
                            let neighbor = native_world::loaded::ChunkPos {
                                x: active.x.checked_add(dx).context("light X overflow")?,
                                z: active.z.checked_add(dz).context("light Z overflow")?,
                            };
                            let unchanged =
                                match (frozen.chunks.get(&neighbor), world.chunks.get(&neighbor)) {
                                    (Some(before), Some(after)) => {
                                        Arc::ptr_eq(before, after)
                                            || ((!check_stored_light
                                                || unchanged_chunk_light_storage(before, after))
                                                && unchanged_chunk_light_behavior(
                                                    frozen, world, before, after, min_y, height,
                                                )?)
                                    }
                                    (None, None) => true,
                                    (None, Some(_)) if arriving(neighbor) => true,
                                    (Some(_), None) if departing(neighbor) => true,
                                    _ => false,
                                };
                            ensure!(unchanged, "active light neighborhood changed");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Register another completed chunk. Unregistered terrain outside every
    /// active chunk's 3x3 neighborhood may have changed since activation;
    /// registered chunks and all active input neighborhoods must be unchanged.
    pub fn initialize_chunk(
        &mut self,
        terrain: &CarvedTerrainWorld,
        pos: native_world::loaded::ChunkPos,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<()> {
        self.validate_active_world(&terrain.world)?;
        ensure!(
            !self.fresh.registered.contains_key(&pos),
            "light chunk is already registered"
        );
        ensure!(
            terrain.completed_decoration.contains(&pos),
            "light initialization requires completed features"
        );
        let mut affected = Vec::with_capacity(9);
        for dz in -1i32..=1 {
            for dx in -1i32..=1 {
                affected.push(native_world::loaded::ChunkPos {
                    x: pos.x.checked_add(dx).context("light X overflow")?,
                    z: pos.z.checked_add(dz).context("light Z overflow")?,
                });
            }
        }
        let updated = if affected
            .iter()
            .any(|p| self.incremental_columns.contains_key(p))
        {
            let max_y = self
                .fresh
                .min_y
                .checked_add(self.fresh.height)
                .context("light height overflow")?;
            let sections = native_world::generation_light::initialized_nonempty_sections(
                &terrain.world,
                self.fresh.min_y.div_euclid(16)..max_y.div_euclid(16),
                [pos],
                |state| generated_state_is_air(registry, state),
            )
            .context("registered light sections are missing or unsupported")?;
            if sections.is_empty() {
                None
            } else {
                let mut tracker =
                    self.section_tracker(terrain, affected.iter().copied(), registry)?;
                let changes: Vec<_> = sections
                    .iter()
                    .map(|&(position, y)| (position, y, true))
                    .collect();
                tracker.apply_statuses(&changes).context(
                    "registration light section allocation is incomplete or unsupported",
                )?;
                let after = tracker.snapshot();
                Some(
                    affected
                        .iter()
                        .map(|&p| {
                            Ok((
                                p,
                                after
                                    .complete_column(p)
                                    .context("registration light column missing")?,
                            ))
                        })
                        .collect::<Result<Vec<_>>>()?,
                )
            }
        } else {
            None
        };
        self.fresh.initialize_chunk(terrain, pos, registry)?;
        if let Some(columns) = updated {
            self.incremental_columns.extend(columns);
        }
        if self.frozen_world.is_some() {
            self.frozen_world = Some(Arc::clone(&terrain.world));
        }
        Ok(())
    }

    /// Capture a revision without modifying the world or a previous snapshot.
    pub fn snapshot(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        self.snapshot_for(terrain, covered, registry, &self.active)
    }

    /// Branch the exact registered-section and visible-light revision. The
    /// result is detached; publishing its later updates requires validating
    /// the generation and live-session revisions separately.
    pub fn section_tracker(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::SectionLightTracker> {
        let visible = self.snapshot(terrain, covered, registry)?;
        native_world::generation_light::SectionLightTracker::new(
            visible,
            self.fresh.data_sections.iter().copied(),
            self.active.clone(),
        )
        .context("registered light section history differs")
    }

    /// Activate one initialized chunk and return the requested visible data.
    /// Failed calculation leaves the prior activation state untouched.
    pub fn activate(
        &mut self,
        terrain: &CarvedTerrainWorld,
        pos: native_world::loaded::ChunkPos,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        self.fresh.validate_terrain(terrain)?;
        ensure!(
            self.fresh.sky_sources.contains_key(&pos),
            "light chunk is not initialized"
        );
        ensure!(!self.active.contains(&pos), "light chunk is already active");
        let mut overlaps = false;
        for dz in -1i32..=1 {
            for dx in -1i32..=1 {
                let affected = native_world::loaded::ChunkPos {
                    x: pos.x.checked_add(dx).context("light X overflow")?,
                    z: pos.z.checked_add(dz).context("light Z overflow")?,
                };
                overlaps |= self.incremental_columns.contains_key(&affected);
            }
        }
        if let Some(frozen) = &self.frozen_world {
            for dz in -1i32..=1 {
                for dx in -1i32..=1 {
                    let neighbor = native_world::loaded::ChunkPos {
                        x: pos.x.checked_add(dx).context("light X overflow")?,
                        z: pos.z.checked_add(dz).context("light Z overflow")?,
                    };
                    let same = match (
                        frozen.chunks.get(&neighbor),
                        terrain.world.chunks.get(&neighbor),
                    ) {
                        (Some(before), Some(now)) => {
                            Arc::ptr_eq(before, now)
                                || unchanged_chunk_light_behavior(
                                    frozen,
                                    &terrain.world,
                                    before,
                                    now,
                                    self.fresh.min_y,
                                    self.fresh.height,
                                )?
                        }
                        (None, None) => true,
                        _ => false,
                    };
                    ensure!(same, "light inputs changed before activation");
                }
            }
        }
        let covered: BTreeSet<_> = covered.into_iter().collect();
        if overlaps {
            let mut area = Vec::with_capacity(25);
            for dz in -2i32..=2 {
                for dx in -2i32..=2 {
                    area.push(native_world::loaded::ChunkPos {
                        x: pos.x.checked_add(dx).context("light X overflow")?,
                        z: pos.z.checked_add(dz).context("light Z overflow")?,
                    });
                }
            }
            let light_world = self.frozen_world.as_deref().unwrap_or(&terrain.world);
            let max_y = self
                .fresh
                .min_y
                .checked_add(self.fresh.height)
                .context("light height overflow")?;
            let bounds = native_world::block_light::LightBounds::new(self.fresh.min_y, max_y)
                .context("unsupported light bounds")?;
            let before = self.snapshot(terrain, area.iter().copied(), registry)?;
            let after_block = native_world::generation_block_light::activate_generated_block_light(
                light_world,
                bounds,
                &before,
                pos,
            )
            .context("incremental block light activation inputs are incomplete or unsupported")?;
            let after = if self.fresh.has_skylight {
                native_world::generation_sky_light::activate_generated_sky_light(
                    light_world,
                    bounds,
                    &after_block,
                    pos,
                    &self.fresh.sky_sources,
                )
                .with_context(|| {
                    let missing_sources: Vec<_> = [(0, 0), (1, 0), (-1, 0), (0, 1), (0, -1)]
                        .into_iter()
                        .filter_map(|(dx, dz)| {
                            let p = native_world::loaded::ChunkPos {
                                x: pos.x.checked_add(dx)?,
                                z: pos.z.checked_add(dz)?,
                            };
                            (!self.fresh.sky_sources.contains_key(&p)).then_some(p)
                        })
                        .collect();
                    let missing_sections: Vec<_> = (self.fresh.min_y.div_euclid(16) - 1
                        ..=max_y.div_euclid(16))
                        .filter(|&sy| after_block.sky_section_allocated(pos, sy) != Some(true))
                        .collect();
                    format!("incremental sky light activation inputs are incomplete or unsupported: missing sources {missing_sources:?}, missing target sections {missing_sections:?}")
                })?
            } else {
                after_block
            };
            let mut result = self.snapshot(terrain, covered.iter().copied(), registry)?;
            let mut updated = Vec::with_capacity(area.len());
            for &column in &area {
                let value = after
                    .complete_column(column)
                    .context("activation light column missing")?;
                if covered.contains(&column) {
                    result.insert_complete_column(column, value.clone());
                }
                updated.push((column, value));
            }
            self.incremental_columns.extend(updated);
            self.active.insert(pos);
            if self.frozen_world.is_none() {
                self.frozen_world = Some(Arc::clone(&terrain.world));
            }
            return Ok(result);
        }
        let mut active = self.active.clone();
        active.insert(pos);
        let snapshot = self.snapshot_for(terrain, covered, registry, &active)?;
        if self.frozen_world.is_none() {
            self.frozen_world = Some(Arc::clone(&terrain.world));
        }
        self.active = active;
        Ok(snapshot)
    }

    fn snapshot_for(
        &self,
        terrain: &CarvedTerrainWorld,
        covered: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        active: &BTreeSet<native_world::loaded::ChunkPos>,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        use native_world::generation_light::{VisibleLayers, VisibleLightColumn};
        use native_world::loaded::ChunkPos;

        let covered: BTreeSet<_> = covered.into_iter().collect();
        let mut snapshot = self
            .fresh
            .snapshot(terrain, covered.iter().copied(), registry)?;
        for pos in covered {
            if let Some(column) = self.incremental_columns.get(&pos) {
                snapshot.insert_complete_column(pos, column.clone());
                continue;
            }
            // Propagation loses at least one level per horizontal step, so a
            // source more than one chunk away cannot reach this column.
            let affected = (-1i32..=1).any(|dz| {
                (-1i32..=1).any(|dx| {
                    pos.x
                        .checked_add(dx)
                        .zip(pos.z.checked_add(dz))
                        .is_some_and(|(x, z)| active.contains(&ChunkPos { x, z }))
                })
            });
            if !affected {
                continue;
            }
            // Unregistered proto-chunk writes do not enqueue light updates.
            // Replay against the immutable blocks used for the activation.
            let light_world = self.frozen_world.as_deref().unwrap_or(&terrain.world);
            let block = self.fresh.calculate_block_light_in_world(
                terrain,
                light_world,
                pos,
                active,
                registry,
            )?;
            let sky = if self.fresh.has_skylight {
                self.fresh.calculate_sky_light_in_world(
                    terrain,
                    light_world,
                    pos,
                    active,
                    registry,
                )?
            } else {
                VisibleLayers::new()
            };
            let mut visible_block = VisibleLayers::new();
            for (y, layer) in block {
                if snapshot
                    .block_section_allocated(pos, y)
                    .context("uncovered block-light column")?
                {
                    visible_block.insert(y, layer);
                }
            }
            let mut visible_sky = VisibleLayers::new();
            for (y, layer) in sky {
                if snapshot
                    .sky_section_allocated(pos, y)
                    .context("uncovered sky-light column")?
                {
                    visible_sky.insert(y, layer);
                }
            }
            snapshot
                .insert_complete_column(pos, VisibleLightColumn::new(visible_block, visible_sky));
        }
        Ok(snapshot)
    }
}

impl CarvedTerrainWorld {
    /// Import saved maps as they were decoded, including stale values and
    /// absent maps. Missing maps are left for Java-style lazy priming.
    pub fn restore_saved_heightmaps(
        &mut self,
        pos: native_world::loaded::ChunkPos,
        saved: &native_persistence::heightmap::SavedGenerationHeightmaps,
    ) -> Result<()> {
        use native_persistence::heightmap::{HeightBounds, SavedGenerationHeightmapKind as Kind};

        ensure!(
            self.world.chunks.contains_key(&pos),
            "generation chunk is missing"
        );
        ensure!(
            saved.bounds()
                == (HeightBounds {
                    min_y: self.min_y,
                    max_y: self
                        .min_y
                        .checked_add(self.height)
                        .context("generation height overflow")?,
                }),
            "saved heightmap bounds differ"
        );
        ensure!(
            !self.ore_ocean_floor_heights.contains_key(&pos)
                && !self.feature_world_surface_heights.contains_key(&pos)
                && !self.final_heightmaps.contains_key(&pos),
            "generation heightmaps were already initialized"
        );
        let read = |kind| {
            saved.first_available(kind, 0, 0).map(|_| {
                std::array::from_fn(|index| {
                    saved
                        .first_available(kind, (index % 16) as i32, (index / 16) as i32)
                        .expect("a saved heightmap contains every column")
                })
            })
        };
        let mut final_maps = ore::FinalHeightmaps {
            values: Box::new([[self.min_y; 256]; 4]),
            primed: 0,
        };
        for (index, kind) in [
            Kind::WorldSurface,
            Kind::OceanFloor,
            Kind::MotionBlocking,
            Kind::MotionBlockingNoLeaves,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(values) = read(kind) {
                final_maps.values[index] = values;
                final_maps.primed |= 1 << index;
            }
        }
        if final_maps.primed != 0 {
            self.final_heightmaps.insert(pos, Arc::new(final_maps));
        }
        if let Some(values) = read(Kind::WorldSurfaceWorldgen) {
            self.feature_world_surface_heights
                .insert(pos, Arc::new(values));
        }
        if let Some(values) = read(Kind::OceanFloorWorldgen) {
            self.ore_ocean_floor_heights.insert(pos, Arc::new(values));
        }
        Ok(())
    }

    /// Capture both world-generation maps and the four final maps immediately
    /// after terrain, before neighboring features can mutate this chunk.
    /// Direct feature section writes intentionally leave all six maps stale.
    pub fn initialize_worldgen_heightmaps(
        &mut self,
        pos: native_world::loaded::ChunkPos,
        tags: &native_resources::heightmap_tags::HeightmapTags,
    ) -> Result<()> {
        use native_world::loaded::BlockStateId;
        ensure!(
            !self.ore_ocean_floor_heights.contains_key(&pos)
                && !self.feature_world_surface_heights.contains_key(&pos)
                && !self.final_heightmaps.contains_key(&pos),
            "generation heightmaps were already initialized"
        );
        let base_x = pos.x.checked_mul(16).context("chunk X overflow")?;
        let base_z = pos.z.checked_mul(16).context("chunk Z overflow")?;
        base_x.checked_add(15).context("chunk X overflow")?;
        base_z.checked_add(15).context("chunk Z overflow")?;
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("generation height overflow")?;
        ensure!(
            self.min_y.rem_euclid(16) == 0 && self.height > 0 && self.height.rem_euclid(16) == 0,
            "invalid generation height"
        );
        let chunk = self
            .world
            .chunks
            .get(&pos)
            .context("generation chunk is missing")?;
        let mut ocean = [self.min_y; 256];
        let mut surface = [self.min_y; 256];
        let mut need_surface = [true; 256];
        let mut need_ocean = [true; 256];
        let mut motion = [self.min_y; 256];
        let mut no_leaves = [self.min_y; 256];
        let mut need_motion = [true; 256];
        let mut need_no_leaves = [true; 256];
        let mut remaining = 1024;
        let mut cache = BTreeMap::<BlockStateId, (bool, bool, bool, bool)>::new();
        let mut classify = |id: BlockStateId| -> Result<(bool, bool, bool, bool)> {
            if let Some(flags) = cache.get(&id) {
                return Ok(*flags);
            }
            let state = self
                .world
                .state(id)
                .context("generation block state is missing")?;
            let air = matches!(
                state.name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            );
            let motion_tags = tags.for_block(&state.name)?;
            let has_fluid = native_world::fluid::FluidState::from_block(state)
                .map_err(anyhow::Error::msg)?
                .is_some();
            ensure!(
                !air || !motion_tags.blocks_motion,
                "air in the heightmap motion tag is unsupported"
            );
            let flags = (
                air,
                motion_tags.blocks_motion,
                motion_tags.blocks_motion_no_leaves,
                has_fluid,
            );
            cache.insert(id, flags);
            Ok(flags)
        };
        for section_y in (self.min_y.div_euclid(16)..max_y.div_euclid(16)).rev() {
            let section = chunk
                .sections
                .get(&i8::try_from(section_y)?)
                .context("generation section is missing")?;
            let blocks = section
                .blocks
                .as_ref()
                .context("generation section blocks are missing")?;
            let first = blocks[0];
            if classify(first)?.0 && blocks.iter().all(|&id| id == first) {
                continue;
            }
            for column in 0..256 {
                if !need_surface[column]
                    && !need_ocean[column]
                    && !need_motion[column]
                    && !need_no_leaves[column]
                {
                    continue;
                }
                for local_y in (0..16usize).rev() {
                    let (is_air, blocks_motion, blocks_motion_no_leaves, has_fluid) =
                        classify(blocks[column + local_y * 256])?;
                    let first_available = section_y * 16 + local_y as i32 + 1;
                    if need_surface[column] && !is_air {
                        surface[column] = first_available;
                        need_surface[column] = false;
                        remaining -= 1;
                    }
                    if need_ocean[column] && blocks_motion {
                        ocean[column] = first_available;
                        need_ocean[column] = false;
                        remaining -= 1;
                    }
                    // Java's priming loop skips air before applying any predicate.
                    if !is_air && need_motion[column] && (blocks_motion || has_fluid) {
                        motion[column] = first_available;
                        need_motion[column] = false;
                        remaining -= 1;
                    }
                    if !is_air && need_no_leaves[column] && (blocks_motion_no_leaves || has_fluid) {
                        no_leaves[column] = first_available;
                        need_no_leaves[column] = false;
                        remaining -= 1;
                    }
                    if !need_surface[column]
                        && !need_ocean[column]
                        && !need_motion[column]
                        && !need_no_leaves[column]
                    {
                        break;
                    }
                }
            }
            if remaining == 0 {
                break;
            }
        }
        self.final_heightmaps.insert(
            pos,
            Arc::new(ore::FinalHeightmaps {
                values: Box::new([surface, ocean, motion, no_leaves]),
                primed: 0b1111,
            }),
        );
        self.ore_ocean_floor_heights.insert(pos, Arc::new(ocean));
        self.feature_world_surface_heights
            .insert(pos, Arc::new(surface));
        Ok(())
    }

    /// Prime missing world-generation maps without replacing saved values.
    /// Saved chunks keep absent final maps unprimed; freshly generated chunks
    /// retain the existing terrain-stage initialization of all six maps.
    pub fn ensure_worldgen_heightmaps(
        &mut self,
        pos: native_world::loaded::ChunkPos,
        tags: &native_resources::heightmap_tags::HeightmapTags,
    ) -> Result<()> {
        self.ensure_requested_worldgen_heightmaps(pos, tags, true, true)
    }

    /// Prime only the requested map, so a later first access can observe
    /// intervening direct section writes just as Java does.
    pub fn ensure_worldgen_heightmap(
        &mut self,
        pos: native_world::loaded::ChunkPos,
        kind: WorldgenHeightmapKind,
        tags: &native_resources::heightmap_tags::HeightmapTags,
    ) -> Result<()> {
        self.ensure_requested_worldgen_heightmaps(
            pos,
            tags,
            kind == WorldgenHeightmapKind::WorldSurface,
            kind == WorldgenHeightmapKind::OceanFloor,
        )
    }

    fn ensure_requested_worldgen_heightmaps(
        &mut self,
        pos: native_world::loaded::ChunkPos,
        tags: &native_resources::heightmap_tags::HeightmapTags,
        surface_requested: bool,
        ocean_requested: bool,
    ) -> Result<()> {
        use native_world::loaded::BlockStateId;

        let need_surface =
            surface_requested && !self.feature_world_surface_heights.contains_key(&pos);
        let need_ocean = ocean_requested && !self.ore_ocean_floor_heights.contains_key(&pos);
        if !need_surface && !need_ocean {
            return Ok(());
        }
        // Generated chunks retain noise-fill flags. Saved chunks deliberately
        // do not manufacture these flags when their terrain is imported.
        if need_surface
            && need_ocean
            && !self.final_heightmaps.contains_key(&pos)
            && self.postprocessing.contains_key(&pos)
        {
            return self.initialize_worldgen_heightmaps(pos, tags);
        }
        pos.x
            .checked_mul(16)
            .and_then(|x| x.checked_add(15))
            .context("chunk X overflow")?;
        pos.z
            .checked_mul(16)
            .and_then(|z| z.checked_add(15))
            .context("chunk Z overflow")?;
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("generation height overflow")?;
        ensure!(
            self.min_y.rem_euclid(16) == 0 && self.height > 0 && self.height.rem_euclid(16) == 0,
            "invalid generation height"
        );
        let chunk = self
            .world
            .chunks
            .get(&pos)
            .context("generation chunk is missing")?;
        let mut surface = [self.min_y; 256];
        let mut ocean = [self.min_y; 256];
        let mut pending_surface = [need_surface; 256];
        let mut pending_ocean = [need_ocean; 256];
        let mut remaining = 256 * (usize::from(need_surface) + usize::from(need_ocean));
        let mut cache = BTreeMap::<BlockStateId, (bool, bool)>::new();
        let mut classify = |id: BlockStateId| -> Result<(bool, bool)> {
            if let Some(&flags) = cache.get(&id) {
                return Ok(flags);
            }
            let state = self
                .world
                .state(id)
                .context("generation block state is missing")?;
            let air = matches!(
                state.name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            );
            let motion = tags.for_block(&state.name)?.blocks_motion;
            ensure!(
                !air || !motion,
                "air in the heightmap motion tag is unsupported"
            );
            let flags = (air, motion);
            cache.insert(id, flags);
            Ok(flags)
        };
        for section_y in (self.min_y.div_euclid(16)..max_y.div_euclid(16)).rev() {
            let section = chunk
                .sections
                .get(&i8::try_from(section_y)?)
                .context("generation section is missing")?;
            let blocks = section
                .blocks
                .as_ref()
                .context("generation section blocks are missing")?;
            let first = blocks[0];
            if classify(first)?.0 && blocks.iter().all(|&id| id == first) {
                continue;
            }
            for column in 0..256 {
                if !pending_surface[column] && !pending_ocean[column] {
                    continue;
                }
                for local_y in (0..16usize).rev() {
                    let (air, motion) = classify(blocks[column + local_y * 256])?;
                    let height = section_y * 16 + local_y as i32 + 1;
                    if pending_surface[column] && !air {
                        surface[column] = height;
                        pending_surface[column] = false;
                        remaining -= 1;
                    }
                    if pending_ocean[column] && motion {
                        ocean[column] = height;
                        pending_ocean[column] = false;
                        remaining -= 1;
                    }
                    if !pending_surface[column] && !pending_ocean[column] {
                        break;
                    }
                }
            }
            if remaining == 0 {
                break;
            }
        }
        if need_surface {
            self.feature_world_surface_heights
                .insert(pos, Arc::new(surface));
        }
        if need_ocean {
            self.ore_ocean_floor_heights.insert(pos, Arc::new(ocean));
        }
        Ok(())
    }

    /// Current generation-only values, including intentionally stale values
    /// after a direct feature section write. They are not final heightmaps.
    pub fn worldgen_heightmaps(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Option<(&[i32; 256], &[i32; 256])> {
        Some((
            self.feature_world_surface_heights.get(&pos)?.as_ref(),
            self.ore_ocean_floor_heights.get(&pos)?.as_ref(),
        ))
    }

    /// Read one map without causing either map to be primed.
    pub fn worldgen_heightmap(
        &self,
        pos: native_world::loaded::ChunkPos,
        kind: WorldgenHeightmapKind,
    ) -> Option<&[i32; 256]> {
        match kind {
            WorldgenHeightmapKind::WorldSurface => self.feature_world_surface_heights.get(&pos),
            WorldgenHeightmapKind::OceanFloor => self.ore_ocean_floor_heights.get(&pos),
        }
        .map(AsRef::as_ref)
    }

    /// Whether this detached feature candidate represents an already
    /// converted LevelChunk at the given position.
    pub fn is_converted_feature_chunk(&self, pos: native_world::loaded::ChunkPos) -> bool {
        self.converted_feature_chunks.contains(&pos)
    }

    /// Encode the currently present maps without priming or recomputing them.
    /// This is one component of a future chunk save, not permission to save it.
    pub fn generated_heightmap_data(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Result<native_persistence::nbt::Tag> {
        use native_persistence::heightmap::{
            GeneratedHeightmaps, HeightBounds, encode_generated_heightmaps,
        };
        ensure!(
            self.world.chunks.contains_key(&pos),
            "generation chunk is missing"
        );
        let final_maps = self.final_heightmaps.get(&pos);
        let final_map = |index: usize| {
            final_maps
                .and_then(|maps| (maps.primed & (1 << index) != 0).then_some(&maps.values[index]))
        };
        let maps = GeneratedHeightmaps {
            world_surface: final_map(0),
            ocean_floor: final_map(1),
            motion_blocking: final_map(2),
            motion_blocking_no_leaves: final_map(3),
            world_surface_wg: self
                .feature_world_surface_heights
                .get(&pos)
                .map(AsRef::as_ref),
            ocean_floor_wg: self.ore_ocean_floor_heights.get(&pos).map(AsRef::as_ref),
        };
        encode_generated_heightmaps(
            HeightBounds {
                min_y: self.min_y,
                max_y: self
                    .min_y
                    .checked_add(self.height)
                    .context("generation height overflow")?,
            },
            &maps,
        )
    }

    /// Start with a generated chunk without copying its block sections.
    pub fn new(first: MaterializedTerrain) -> Self {
        let MaterializedTerrain {
            world,
            position,
            seed,
            min_y,
            height,
            postprocessing,
            noise_postprocessing,
            surface_postprocessing,
            carver_postprocessing,
        } = first;
        Self {
            world: Arc::new(world),
            seed,
            min_y,
            height,
            completed_decoration: std::collections::BTreeSet::new(),
            has_published_light: false,
            converted_feature_chunks: Arc::new(BTreeSet::new()),
            feature_write_journal: None,
            feature_tick_context: None,
            feature_block_entities: None,
            ore_ocean_floor_heights: BTreeMap::new(),
            feature_world_surface_heights: BTreeMap::new(),
            final_heightmaps: BTreeMap::new(),
            postprocessing: BTreeMap::from([(position, postprocessing)]),
            noise_postprocessing: noise_postprocessing
                .into_iter()
                .map(|value| (position, value))
                .collect(),
            surface_postprocessing: surface_postprocessing
                .into_iter()
                .map(|value| (position, value))
                .collect(),
            carver_postprocessing: carver_postprocessing
                .into_iter()
                .map(|value| (position, value))
                .collect(),
            feature_postprocessing: BTreeMap::new(),
            generated_bee_nests: Arc::new(BTreeMap::new()),
            generated_monster_entities: Arc::new(BTreeMap::new()),
            generated_entity_order: BTreeMap::new(),
            generated_pending_order: BTreeMap::new(),
            generated_entities: Arc::new(BTreeMap::new()),
            generated_poi_changes: Arc::new(BTreeMap::new()),
        }
    }

    /// Remap a chunk's local block and biome IDs without replacing existing
    /// chunks or fluid flags. The caller must also ensure the generator and
    /// active packs match; dimension, seed and bounds alone cannot prove that.
    pub fn insert(&mut self, terrain: &MaterializedTerrain) -> Result<()> {
        ensure!(
            terrain.world.dimension == self.world.dimension,
            "terrain dimension differs"
        );
        ensure!(terrain.seed == self.seed, "terrain seed differs");
        ensure!(
            terrain.min_y == self.min_y && terrain.height == self.height,
            "terrain height range differs"
        );
        ensure!(
            !self.postprocessing.contains_key(&terrain.position),
            "terrain chunk already exists"
        );
        let inserted = Arc::make_mut(&mut self.world)
            .import_chunk(&terrain.world, terrain.position)
            .context("cannot import generated terrain chunk")?;
        ensure!(inserted, "terrain chunk already exists in world");
        self.postprocessing
            .insert(terrain.position, Arc::clone(&terrain.postprocessing));
        if let Some(noise) = &terrain.noise_postprocessing {
            self.noise_postprocessing
                .insert(terrain.position, Arc::clone(noise));
        }
        if let Some(surface) = &terrain.surface_postprocessing {
            self.surface_postprocessing
                .insert(terrain.position, Arc::clone(surface));
        }
        if let Some(carver) = &terrain.carver_postprocessing {
            self.carver_postprocessing
                .insert(terrain.position, Arc::clone(carver));
        }
        Ok(())
    }

    /// Import a captured saved chunk into an intermediate terrain world.
    /// The caller must verify that the source belongs to this generator and
    /// capture. This does not restore generation stages or authorize a save.
    pub fn insert_saved_chunk(
        &mut self,
        source: &native_world::loaded::World,
        pos: native_world::loaded::ChunkPos,
        heightmaps: &native_persistence::heightmap::SavedGenerationHeightmaps,
        marks: Option<&native_core::postprocessing::PostProcessing>,
    ) -> Result<()> {
        ensure!(
            !self.world.chunks.contains_key(&pos),
            "terrain chunk already exists"
        );
        ensure!(
            !self.postprocessing.contains_key(&pos)
                && !self.carver_postprocessing.contains_key(&pos),
            "terrain metadata already exists"
        );
        if let Some(marks) = marks {
            let mut bounds =
                native_core::postprocessing::PostProcessing::new(self.min_y, self.height)
                    .context("invalid generation postprocessing bounds")?;
            ensure!(bounds.append(marks), "saved postprocessing bounds differ");
        }
        let previous = Arc::clone(&self.world);
        let imported = Arc::make_mut(&mut self.world)
            .import_chunk(source, pos)
            .context("cannot import saved terrain chunk");
        match imported {
            Ok(true) => {}
            Ok(false) => {
                self.world = previous;
                bail!("terrain chunk already exists");
            }
            Err(error) => {
                self.world = previous;
                return Err(error);
            }
        }
        if let Err(error) = self.restore_saved_heightmaps(pos, heightmaps) {
            self.world = previous;
            return Err(error);
        }
        // Saved marks are the ordered baseline for later marks, not a claim
        // that the earlier individual noise/surface stages are known.
        if let Some(marks) = marks {
            self.carver_postprocessing
                .insert(pos, Arc::new(marks.clone()));
        }
        Ok(())
    }

    /// A snapshot retains its existing chunks when another chunk is inserted.
    pub fn snapshot(&self) -> Arc<native_world::loaded::World> {
        Arc::clone(&self.world)
    }

    /// Capture the visible state of a fresh, unpropagated light engine after
    /// INITIALIZE_LIGHT has registered these feature-complete chunks. The
    /// caller must provide the complete engine registration set and guarantee
    /// the registered section occupancy has not changed since registration.
    pub fn fresh_generation_light(
        &self,
        registered_chunks: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        covered_columns: impl IntoIterator<Item = native_world::loaded::ChunkPos>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        has_skylight: bool,
    ) -> Result<native_world::generation_light::VisibleLightSnapshot> {
        ensure!(!self.has_published_light, "light was already published");
        let registered: Vec<_> = registered_chunks.into_iter().collect();
        ensure!(
            registered
                .iter()
                .all(|pos| self.completed_decoration.contains(pos)),
            "light initialization requires completed features"
        );
        ensure!(
            self.world
                .chunks
                .values()
                .all(|chunk| !chunk.block_light_correct),
            "fresh light engine cannot contain propagated chunks"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        native_world::block_light::LightBounds::new(self.min_y, max_y)
            .context("unsupported light height")?;
        native_world::generation_light::VisibleLightSnapshot::fresh_after_chunk_initialization(
            &self.world,
            self.min_y.div_euclid(16)..max_y.div_euclid(16),
            registered,
            covered_columns,
            true,
            has_skylight,
            |state| generated_state_is_air(registry, state),
        )
        .context("registered light sections are missing or unsupported")
    }

    /// Calculate a draft block-light snapshot after every feature center that
    /// can write into the three-by-three input area has completed. The caller
    /// must discard the result if any of those blocks are subsequently edited.
    /// This does not initialize sky light, publish arrays, or finish the chunk.
    pub fn calculate_generated_block_light(
        &self,
        center: native_world::loaded::ChunkPos,
    ) -> Result<native_world::generation_light::VisibleLayers> {
        let bounds = self.generated_light_bounds(center)?;
        native_world::generation_block_light::initialize_generated_block_light(
            &self.world,
            bounds,
            center,
        )
        .context("generated block-light inputs are missing or unsupported")
    }

    /// Calculate draft sky light for a dimension known to have skylight.
    /// The result is invalid after subsequent block edits and is not published.
    pub fn calculate_generated_sky_light(
        &self,
        center: native_world::loaded::ChunkPos,
    ) -> Result<native_world::generation_light::VisibleLayers> {
        let bounds = self.generated_light_bounds(center)?;
        native_world::generation_sky_light::initialize_generated_sky_light(
            &self.world,
            bounds,
            center,
        )
        .context("generated sky-light inputs are missing or unsupported")
    }

    /// Publish calculated light arrays into an intermediate chunk snapshot.
    /// The caller must resolve the active dimension type's skylight capability.
    /// This neither changes the generation status nor makes the chunk saveable.
    pub fn initialize_generated_lighting(
        &mut self,
        center: native_world::loaded::ChunkPos,
        has_sky_light: bool,
    ) -> Result<()> {
        use native_world::loaded::Section;

        let block = self.calculate_generated_block_light(center)?;
        let sky = if has_sky_light {
            Some(self.calculate_generated_sky_light(center)?)
        } else {
            None
        };
        let mut chunk = (**self
            .world
            .chunks
            .get(&center)
            .context("light chunk is missing")?)
        .clone();
        for (&section_y, block_layer) in &block {
            let key = i8::try_from(section_y).context("light section outside supported range")?;
            let section = chunk.sections.entry(key).or_insert_with(|| {
                Arc::new(Section {
                    blocks: None,
                    biomes: None,
                    block_light: None,
                    sky_light: None,
                })
            });
            let section = Arc::make_mut(section);
            section.block_light = Some(Box::new(**block_layer));
            section.sky_light = match &sky {
                Some(layers) => Some(Box::new(
                    **layers
                        .get(&section_y)
                        .context("sky-light section missing")?,
                )),
                None => None,
            };
        }
        chunk.block_light_correct = true;
        Arc::make_mut(&mut self.world)
            .chunks
            .insert(center, Arc::new(chunk));
        self.has_published_light = true;
        Ok(())
    }

    /// Initialize using the cached dimension settings selected from the same
    /// world preset and active data packs as the generated terrain.
    pub fn initialize_lighting_for_dimension(
        &mut self,
        center: native_world::loaded::ChunkPos,
        settings: &native_resources::dimension_lighting::GeneratedDimensionLighting,
    ) -> Result<()> {
        let dimension = ResourceId::parse(&self.world.dimension)?;
        ensure!(
            dimension == settings.dimension,
            "lighting dimension differs from terrain"
        );
        ensure!(
            self.min_y == settings.min_y && self.height == settings.height,
            "lighting height differs from terrain"
        );
        let name = settings
            .dimension_type
            .as_ref()
            .map(|id| format!("{}:{}", id.namespace, id.path));
        if let Some(existing) = &self.world.dimension_type {
            ensure!(
                Some(existing) == name.as_ref(),
                "lighting dimension type differs from terrain"
            );
        }
        if let Some(existing) = &self.world.inline_dimension_type {
            ensure!(
                Some(existing) == settings.inline_dimension_type.as_ref(),
                "inline lighting dimension type differs from terrain"
            );
        }
        self.initialize_generated_lighting(center, settings.has_skylight)?;
        if self.world.dimension_type != name
            || self.world.inline_dimension_type != settings.inline_dimension_type
        {
            let world = Arc::make_mut(&mut self.world);
            world.dimension_type = name;
            world.inline_dimension_type = settings.inline_dimension_type.clone();
        }
        Ok(())
    }

    fn generated_light_bounds(
        &self,
        center: native_world::loaded::ChunkPos,
    ) -> Result<native_world::block_light::LightBounds> {
        for dz in -2i32..=2 {
            for dx in -2i32..=2 {
                let position = native_world::loaded::ChunkPos {
                    x: center.x.checked_add(dx).context("light chunk X overflow")?,
                    z: center.z.checked_add(dz).context("light chunk Z overflow")?,
                };
                ensure!(
                    self.completed_decoration.contains(&position),
                    "surrounding feature centers have not all completed"
                );
            }
        }
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        native_world::block_light::LightBounds::new(self.min_y, max_y)
            .context("unsupported generated light bounds")
    }

    /// Known nests produced by tree decoration in these intermediate chunks.
    /// Other block-entity data may still be unavailable.
    pub fn generated_bee_nests(&self) -> impl Iterator<Item = &GeneratedBeeNest> {
        self.generated_bee_nests.values()
    }

    /// Known generated chests and spawners, including unresolved chest
    /// placeholders. These intermediate chunks are not yet ready to save.
    pub fn generated_monster_entities(&self) -> impl Iterator<Item = &GeneratedMonsterRoomEntity> {
        self.generated_monster_entities
            .values()
            .filter_map(Option::as_ref)
    }

    /// Records captured by the generation path for this chunk, in insertion
    /// order. Other unimplemented feature and mob sources may still be missing.
    pub fn recorded_generated_entities(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Result<&[native_persistence::nbt::Tag]> {
        ensure!(
            self.world.chunks.contains_key(&pos),
            "generated entity chunk is missing"
        );
        Ok(self
            .generated_entities
            .get(&pos)
            .map(|values| values.as_slice())
            .unwrap_or_default())
    }

    /// POI-changing WorldGenRegion writes submitted by completed feature
    /// attempts, in their recorded order for this chunk. This does not include
    /// loaded POIs, direct section writes, queued server task ordering, or
    /// postprocessing. Same-POI block changes are omitted, so these records
    /// are not a complete block history, POI snapshot, or save authority.
    pub fn recorded_generation_poi_changes(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Result<&[native_persistence::poi::PoiBlockChange]> {
        ensure!(
            self.world.chunks.contains_key(&pos),
            "generated POI chunk is missing"
        );
        Ok(self
            .generated_poi_changes
            .get(&pos)
            .map(|changes| changes.as_slice())
            .unwrap_or_default())
    }

    /// Prepare known block entities after checking every block in this chunk.
    /// This intermediate list does not authorize saving the rest of the chunk.
    pub fn generated_block_entity_data(
        &self,
        pos: native_world::loaded::ChunkPos,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<native_persistence::nbt::Tag> {
        self.generated_block_entity_data_with(pos, |state| {
            registry
                .is_canonical_state(&state.name, &state.properties)
                .then(|| registry.has_block_entity(&state.name))
                .flatten()
        })
    }

    fn generated_block_entity_data_with(
        &self,
        pos: native_world::loaded::ChunkPos,
        mut has_entity: impl FnMut(&native_world::loaded::BlockState) -> Option<bool>,
    ) -> Result<native_persistence::nbt::Tag> {
        use native_persistence::nbt::{Tag, TagType};
        use native_world::loaded::BlockState;

        ensure!(
            !self.converted_feature_chunks.contains(&pos) || self.feature_block_entities.is_none(),
            "converted block entities require postprocessing reconciliation"
        );
        let chunk = self
            .world
            .chunks
            .get(&pos)
            .context("generated chunk is missing")?;
        ensure!(chunk.position == pos, "generated chunk position mismatch");
        ensure!(
            self.min_y.rem_euclid(16) == 0 && self.height > 0 && self.height % 16 == 0,
            "invalid generated height"
        );
        let end_y = self
            .min_y
            .checked_add(self.height)
            .context("generated height overflow")?;
        let origin_x = pos
            .x
            .checked_mul(16)
            .context("generated chunk X overflow")?;
        let origin_z = pos
            .z
            .checked_mul(16)
            .context("generated chunk Z overflow")?;
        // Positions are ordered by X, then Y and Z. Restrict iteration to
        // this chunk's X columns before checking its Z coordinate.
        let x_range = [origin_x, i32::MIN, i32::MIN]..=[origin_x + 15, i32::MAX, i32::MAX];
        let belongs_z = |p: [i32; 3]| p[2].div_euclid(16) == pos.z;
        let mut entities = BTreeMap::<[i32; 3], (BlockState, Tag)>::new();
        let mut pending_positions = std::collections::BTreeSet::new();
        for (&p, nest) in self
            .generated_bee_nests
            .range(x_range.clone())
            .filter(|(p, _)| belongs_z(**p))
        {
            ensure!(p == nest.position, "generated nest position mismatch");
            let state = self
                .world
                .block(p[0], p[1], p[2])
                .context("generated nest block is missing")?;
            ensure!(
                state.name == "minecraft:bee_nest",
                "generated nest block mismatch"
            );
            ensure!(
                entities
                    .insert(p, (state.clone(), nest.block_entity()))
                    .is_none(),
                "duplicate generated block entity"
            );
        }
        for (&p, entity) in self
            .generated_monster_entities
            .range(x_range)
            .filter(|(p, _)| belongs_z(**p))
        {
            let (state, data) = match entity.as_ref().context("generated spawner is unfinished")? {
                GeneratedMonsterRoomEntity::Chest(chest) => {
                    ensure!(p == chest.position, "generated chest position mismatch");
                    let expected = chest.block_state();
                    (
                        BlockState {
                            name: expected.name.to_string_lossy(),
                            properties: expected
                                .properties
                                .iter()
                                .map(|(k, v)| (k.to_string_lossy(), v.to_string_lossy()))
                                .collect(),
                        },
                        chest.block_entity(),
                    )
                }
                GeneratedMonsterRoomEntity::Spawner(spawner) => {
                    ensure!(p == spawner.position, "generated spawner position mismatch");
                    (
                        BlockState {
                            name: "minecraft:spawner".into(),
                            properties: BTreeMap::new(),
                        },
                        spawner.block_entity(),
                    )
                }
                GeneratedMonsterRoomEntity::CaveSpiderSpawner(spawner) => {
                    ensure!(p == spawner.position, "generated spawner position mismatch");
                    (
                        BlockState {
                            name: "minecraft:spawner".into(),
                            properties: BTreeMap::new(),
                        },
                        spawner.block_entity(),
                    )
                }
                GeneratedMonsterRoomEntity::Brushable(brushable) => {
                    ensure!(
                        p == brushable.position,
                        "generated brushable position mismatch"
                    );
                    (brushable.state.clone(), brushable.block_entity())
                }
                GeneratedMonsterRoomEntity::Vault(vault) => {
                    ensure!(p == vault.position, "generated vault position mismatch");
                    (vault.state.clone(), vault.block_entity())
                }
                GeneratedMonsterRoomEntity::DecoratedPot(pot) => {
                    ensure!(
                        p == pot.position,
                        "generated decorated pot position mismatch"
                    );
                    (pot.state.clone(), pot.block_entity())
                }
                GeneratedMonsterRoomEntity::Barrel(barrel) => {
                    ensure!(p == barrel.position, "generated barrel position mismatch");
                    (barrel.state.clone(), barrel.block_entity())
                }
                GeneratedMonsterRoomEntity::Hopper(hopper) => {
                    ensure!(p == hopper.position, "generated hopper position mismatch");
                    (hopper.state.clone(), hopper.block_entity())
                }
                GeneratedMonsterRoomEntity::Dispenser(dispenser) => {
                    ensure!(
                        p == dispenser.position,
                        "generated dispenser position mismatch"
                    );
                    (dispenser.state.clone(), dispenser.block_entity())
                }
                GeneratedMonsterRoomEntity::TrialSpawner(spawner) => {
                    ensure!(
                        p == spawner.position,
                        "generated trial spawner position mismatch"
                    );
                    (spawner.state.clone(), spawner.block_entity())
                }
                GeneratedMonsterRoomEntity::Gateway { position, exit, exact } => {
                    ensure!(p == *position, "generated gateway position mismatch");
                    ensure!(exit.is_some() || !exact, "gateway exact flag has no exit");
                    (
                        BlockState {
                            name: "minecraft:end_gateway".into(),
                            properties: BTreeMap::new(),
                        },
                        native_persistence::generated_end_gateway::live(p, *exit, *exact),
                    )
                }
                GeneratedMonsterRoomEntity::PendingGateway { position } => {
                    ensure!(p == *position, "pending gateway position mismatch");
                    pending_positions.insert(p);
                    (
                        BlockState {
                            name: "minecraft:end_gateway".into(),
                            properties: BTreeMap::new(),
                        },
                        native_persistence::generated_end_gateway::pending(p),
                    )
                }
                GeneratedMonsterRoomEntity::EmptyChest(chest) => {
                    ensure!(
                        p == chest.position,
                        "generated empty chest position mismatch"
                    );
                    (chest.state.clone(), chest.block_entity())
                }
                GeneratedMonsterRoomEntity::PendingChest { position, state }
                | GeneratedMonsterRoomEntity::PendingPotentSulfur { position, state } => {
                    ensure!(p == *position, "pending block entity position mismatch");
                    pending_positions.insert(p);
                    (
                        state.clone(),
                        Tag::Compound(vec![
                            ("id".into(), Tag::String("DUMMY".into())),
                            ("x".into(), Tag::Int(p[0])),
                            ("y".into(), Tag::Int(p[1])),
                            ("z".into(), Tag::Int(p[2])),
                        ]),
                    )
                }
            };
            ensure!(
                entities.insert(p, (state, data)).is_none(),
                "duplicate generated block entity"
            );
        }
        let mut resolved = vec![None; self.world.state_count()];
        let mut values = BTreeMap::new();
        for sy in (self.min_y / 16)..(end_y / 16) {
            let section = chunk
                .sections
                .get(&i8::try_from(sy)?)
                .context("generated section is missing")?;
            let blocks = section
                .blocks
                .as_ref()
                .context("generated block data is missing")?;
            for (index, id) in blocks.iter().enumerate() {
                let state = self
                    .world
                    .state(*id)
                    .context("generated block state is missing")?;
                let is_entity = match resolved[id.0 as usize] {
                    Some(value) => value,
                    None => {
                        let value = has_entity(state).with_context(|| {
                            format!(
                                "generated block entity classification is unknown for {state:?}"
                            )
                        })?;
                        resolved[id.0 as usize] = Some(value);
                        value
                    }
                };
                if is_entity {
                    let p = [
                        origin_x + (index % 16) as i32,
                        sy * 16 + (index / 256) as i32,
                        origin_z + ((index / 16) % 16) as i32,
                    ];
                    let (expected, data) = entities
                        .remove(&p)
                        .context("generated block entity data is missing")?;
                    ensure!(&expected == state, "generated block entity state mismatch");
                    values.insert(p, data);
                }
            }
        }
        ensure!(
            entities.is_empty(),
            "generated block entity has no matching block"
        );
        let pending = self.generated_pending_order.get(&pos);
        ensure!(
            pending.map_or(pending_positions.is_empty(), |history| history.members()
                == &pending_positions),
            "generated pending block entity order does not match positions"
        );
        let empty_live = entity_order::LivePositions::default();
        let live = self
            .generated_entity_order
            .get(&pos)
            .map(Arc::as_ref)
            .unwrap_or(&empty_live);
        let order = live.saving_order_with_pending(pending.map(Arc::as_ref))?;
        let ordered = order
            .into_iter()
            .map(|p| {
                values
                    .remove(&p)
                    .context("generated block entity order has an unknown position")
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            values.is_empty(),
            "generated block entity order is missing positions"
        );
        Ok(Tag::List {
            element_type: TagType::Compound,
            values: ordered,
        })
    }

    /// Return the already-primed first-available Y without recomputing stale
    /// generation heightmaps. None means the requested map is not primed.
    pub fn primed_mob_spawn_height(
        &self,
        x: i32,
        z: i32,
        kind: native_resources::mob_spawn_placement::MobSpawnHeightmap,
    ) -> Result<Option<i32>> {
        use native_resources::mob_spawn_placement::MobSpawnHeightmap;
        let pos = native_world::loaded::ChunkPos {
            x: x.div_euclid(16),
            z: z.div_euclid(16),
        };
        ensure!(
            self.world.chunks.contains_key(&pos),
            "mob spawn heightmap chunk is missing"
        );
        let index = (x.rem_euclid(16) + z.rem_euclid(16) * 16) as usize;
        let map = match kind {
            MobSpawnHeightmap::WorldSurface => 0,
            MobSpawnHeightmap::OceanFloor => 1,
            MobSpawnHeightmap::MotionBlocking => 2,
            MobSpawnHeightmap::MotionBlockingNoLeaves => 3,
        };
        Ok(self
            .final_heightmaps
            .get(&pos)
            .filter(|maps| maps.primed & (1 << map) != 0)
            .map(|maps| maps.values[map][index]))
    }

    /// Z, X, Y order, with Y measured from this collection's minimum height.
    pub fn fluid_postprocessing(&self, pos: native_world::loaded::ChunkPos) -> Option<&[bool]> {
        self.postprocessing.get(&pos).map(AsRef::as_ref)
    }

    /// Only the ordered noise-fill marks; later generation marks are separate.
    pub fn noise_postprocessing(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Option<&native_core::postprocessing::PostProcessing> {
        self.noise_postprocessing.get(&pos).map(AsRef::as_ref)
    }

    /// Ordered marks through the surface stage; carver marks are not included.
    pub fn surface_postprocessing(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Option<&native_core::postprocessing::PostProcessing> {
        self.surface_postprocessing.get(&pos).map(AsRef::as_ref)
    }

    /// Ordered marks through the carver stage, when all prior history is known.
    pub fn carver_postprocessing(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Option<&native_core::postprocessing::PostProcessing> {
        self.carver_postprocessing.get(&pos).map(AsRef::as_ref)
    }

    /// Marks added by features only, in their original per-section order.
    /// The preceding carver list must be retained separately.
    pub fn feature_postprocessing(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Option<&native_core::postprocessing::PostProcessing> {
        self.feature_postprocessing.get(&pos).map(AsRef::as_ref)
    }

    /// Marks through the features executed so far, if the complete preceding
    /// carver history is available. The chunk may still need more features.
    pub fn postprocessing_marks_to_date(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Option<native_core::postprocessing::PostProcessing> {
        let mut marks = self.carver_postprocessing.get(&pos)?.as_ref().clone();
        if let Some(features) = self.feature_postprocessing.get(&pos) {
            if !marks.append(features) {
                return None;
            }
        }
        Some(marks)
    }

    /// Encode the complete retained history for this intermediate chunk.
    /// This does not verify other chunk data or permit writing a world.
    pub fn generated_postprocessing_data(
        &self,
        pos: native_world::loaded::ChunkPos,
    ) -> Result<native_persistence::nbt::Tag> {
        ensure!(
            self.world.chunks.contains_key(&pos),
            "generated chunk is missing"
        );
        let marks = self
            .postprocessing_marks_to_date(pos)
            .context("generation postprocessing history is missing")?;
        Ok(native_persistence::postprocessing::encode(&marks))
    }
}

/// Resolve supported generated block states without a generated block report.
pub fn resolve_generated_terrain_state(
    value: &Value,
    registry: &native_resources::block_registry::GeneratedBlockRegistry,
) -> Result<native_world::loaded::BlockState> {
    let (name, properties) = registry.resolve(value)?;
    Ok(native_world::loaded::BlockState { name, properties })
}

impl MaterializedTerrain {
    pub fn world(&self) -> &native_world::loaded::World {
        &self.world
    }

    /// Z, X, Y order, matching the generated terrain's original flags.
    pub fn fluid_postprocessing(&self) -> &[bool] {
        &self.postprocessing
    }

    /// Only the ordered noise-fill marks, not the later surface/carver marks.
    pub fn noise_postprocessing(&self) -> Option<&native_core::postprocessing::PostProcessing> {
        self.noise_postprocessing.as_deref()
    }

    /// Ordered marks through the surface stage; carver marks are not included.
    pub fn surface_postprocessing(&self) -> Option<&native_core::postprocessing::PostProcessing> {
        self.surface_postprocessing.as_deref()
    }

    /// Ordered marks through the carver stage, when all prior history is known.
    pub fn carver_postprocessing(&self) -> Option<&native_core::postprocessing::PostProcessing> {
        self.carver_postprocessing.as_deref()
    }

    /// Query a local X/Z and absolute Y without exposing the storage layout.
    pub fn fluid_postprocessing_at(&self, x: u8, y: i32, z: u8) -> Option<bool> {
        if x >= 16 || z >= 16 {
            return None;
        }
        let y = usize::try_from(y.checked_sub(self.min_y)?).ok()?;
        let height = usize::try_from(self.height).ok()?;
        if y >= height {
            return None;
        }
        self.postprocessing
            .get((usize::from(z) * 16 + usize::from(x)) * height + y)
            .copied()
    }

    pub fn min_y(&self) -> i32 {
        self.min_y
    }
    pub fn height(&self) -> i32 {
        self.height
    }
    /// Transfer the chunk and its unconsumed postprocessing flags together.
    pub fn into_parts(
        self,
    ) -> (
        native_world::loaded::World,
        Arc<[bool]>,
        Option<Arc<native_core::postprocessing::PostProcessing>>,
        Option<Arc<native_core::postprocessing::PostProcessing>>,
        Option<Arc<native_core::postprocessing::PostProcessing>>,
    ) {
        (
            self.world,
            self.postprocessing,
            self.noise_postprocessing,
            self.surface_postprocessing,
            self.carver_postprocessing,
        )
    }
}

/// Resolve a generated terrain-stage chunk against the active block-state
/// registry. The resolver must return the complete state, including defaults,
/// and reject identifiers or properties absent from that registry.
pub fn materialize_carved_terrain(
    terrain: SurfaceStageChunk,
    biomes: &QuartBiomeChunk,
    dimension: &str,
    mut resolve: impl FnMut(&Value) -> Result<native_world::loaded::BlockState>,
) -> Result<MaterializedTerrain> {
    use native_world::loaded::{
        BIOME_COUNT, BLOCK_COUNT, BiomeId, BlockStateId, Chunk, ChunkPos, SavedBlockEntities,
        Section, World,
    };

    let dimension = ResourceId::parse(dimension)?;
    ensure!(
        terrain.chunk_position == biomes.chunk,
        "terrain and biome chunk positions differ"
    );
    ensure!(
        terrain.min_y == biomes.min_y && terrain.height == biomes.height,
        "terrain and biome height ranges differ"
    );
    ensure!(
        terrain.height > 0 && terrain.min_y % 16 == 0 && terrain.height % 16 == 0,
        "invalid terrain height range"
    );
    let max_y = terrain
        .min_y
        .checked_add(terrain.height)
        .context("terrain height overflow")?;
    let first_section = terrain.min_y.div_euclid(16);
    let end_section = max_y.div_euclid(16);
    i8::try_from(first_section).context("first terrain section is out of range")?;
    i8::try_from(end_section - 1).context("last terrain section is out of range")?;
    for coord in terrain.chunk_position {
        coord
            .checked_mul(16)
            .and_then(|v| v.checked_add(15))
            .context("terrain chunk coordinate overflow")?;
    }
    let height = usize::try_from(terrain.height)?;
    let expected = height
        .checked_mul(256)
        .context("terrain volume size overflow")?;
    ensure!(
        terrain.states.len() == expected && terrain.fluid_updates.len() == expected,
        "invalid terrain volume length"
    );
    ensure!(
        biomes.indices.len() == height / 4 * 16,
        "invalid biome volume length"
    );

    let position = ChunkPos {
        x: terrain.chunk_position[0],
        z: terrain.chunk_position[1],
    };
    let mut world = World::new(format!("{}:{}", dimension.namespace, dimension.path));
    world.set_biome_world_seed(Some(biomes.seed));
    let mut state_cache: HashMap<*const Value, BlockStateId> = HashMap::new();
    let mut biome_cache: Vec<Option<BiomeId>> = vec![None; biomes.palette.len()];
    let mut sections = BTreeMap::new();
    for section_y in first_section..end_section {
        let offset = usize::try_from(section_y * 16 - terrain.min_y)?;
        let mut blocks = Box::new([BlockStateId(0); BLOCK_COUNT]);
        for y in 0..16usize {
            for z in 0..16usize {
                for x in 0..16usize {
                    let source = &terrain.states[(z * 16 + x) * height + offset + y];
                    let key = Arc::as_ptr(source);
                    let id = if let Some(id) = state_cache.get(&key) {
                        *id
                    } else {
                        let state = resolve(source)?;
                        let id = world.intern_state(state);
                        state_cache.insert(key, id);
                        id
                    };
                    blocks[x + z * 16 + y * 256] = id;
                }
            }
        }
        let mut biome_values = Box::new([BiomeId(0); BIOME_COUNT]);
        for y in 0..4usize {
            for z in 0..4usize {
                for x in 0..4usize {
                    let palette_index = biomes.indices[(z * 4 + x) * (height / 4) + offset / 4 + y];
                    let cache = biome_cache
                        .get_mut(palette_index)
                        .context("invalid biome palette index")?;
                    let id = if let Some(id) = *cache {
                        id
                    } else {
                        let biome = &biomes.palette[palette_index];
                        let id = world.intern_biome(format!("{}:{}", biome.namespace, biome.path));
                        *cache = Some(id);
                        id
                    };
                    biome_values[x + z * 4 + y * 16] = id;
                }
            }
        }
        sections.insert(
            i8::try_from(section_y)?,
            Arc::new(Section {
                blocks: Some(blocks),
                biomes: Some(biome_values),
                block_light: None,
                sky_light: None,
            }),
        );
    }
    world.chunks.insert(
        position,
        Arc::new(Chunk {
            position,
            status: Some("minecraft:terrain".into()),
            block_light_correct: false,
            sections,
        }),
    );
    world
        .saved_block_entities
        .insert(position, SavedBlockEntities::Unavailable);
    Ok(MaterializedTerrain {
        world,
        position,
        seed: biomes.seed,
        min_y: terrain.min_y,
        height: terrain.height,
        postprocessing: Arc::from(terrain.fluid_updates.into_boxed_slice()),
        noise_postprocessing: terrain.noise_postprocessing.map(Arc::new),
        surface_postprocessing: terrain.surface_postprocessing.map(Arc::new),
        carver_postprocessing: terrain.carver_postprocessing.map(Arc::new),
    })
}
impl QuartBiomeChunk {
    /// Decode all saved quart biomes for the dimension into generation order.
    /// The caller must validate IDs against the captured active biome registry.
    /// Missing data or an earlier chunk stage is not silently regenerated.
    pub fn from_saved_chunk(
        saved: &native_persistence::world::LoadedChunk,
        seed: i64,
        min_y: i32,
        height: i32,
        mut validate_biome: impl FnMut(&ResourceId) -> Result<()>,
    ) -> Result<Self> {
        ensure!(
            saved.data_version == native_persistence::world::TARGET_DATA_VERSION,
            "unsupported saved biome data version"
        );
        let status = saved
            .status
            .as_ref()
            .context("saved chunk status is missing")?;
        let status = String::from_utf16(&status.0).context("invalid saved chunk status")?;
        let status =
            schedule::GenerationStage::from_id(&status).context("unknown saved chunk status")?;
        ensure!(
            status >= schedule::GenerationStage::Biomes,
            "saved chunk has not generated biomes"
        );
        ensure!(
            height > 0
                && height <= 4096
                && min_y % 16 == 0
                && height % 16 == 0
                && min_y.checked_add(height).is_some()
                && min_y / 16 >= i32::from(i8::MIN)
                && (min_y + height - 1) / 16 <= i32::from(i8::MAX),
            "invalid biome height range"
        );
        let section_count = usize::try_from(height / 16)?;
        let volume = section_count
            .checked_mul(64)
            .context("biome volume size overflow")?;
        let mut sections = BTreeMap::new();
        for section in &saved.sections {
            ensure!(
                sections.insert(i32::from(section.y), section).is_none(),
                "duplicate saved biome section"
            );
        }
        let mut palette = Vec::new();
        let mut lookup = BTreeMap::new();
        let mut indices = vec![0; volume];
        let quart_height = usize::try_from(height / 4)?;
        for section_index in 0..section_count {
            let y = min_y / 16 + i32::try_from(section_index)?;
            let section = sections
                .get(&y)
                .with_context(|| format!("missing biome section {y}"))?;
            let saved_palette = section
                .biomes
                .as_ref()
                .with_context(|| format!("missing biome palette in section {y}"))?;
            ensure!(
                saved_palette.indices.len() == 64 && !saved_palette.names.is_empty(),
                "invalid saved biome palette"
            );
            let mut remap = Vec::with_capacity(saved_palette.names.len());
            for name in &saved_palette.names {
                let name = String::from_utf16(&name.0).context("invalid saved biome ID")?;
                let biome = ResourceId::parse(&name)?;
                let index = if let Some(&index) = lookup.get(&biome) {
                    index
                } else {
                    validate_biome(&biome)?;
                    let index = palette.len();
                    lookup.insert(biome.clone(), index);
                    palette.push(biome);
                    index
                };
                remap.push(index);
            }
            for local_y in 0..4 {
                for z in 0..4 {
                    for x in 0..4 {
                        let source = x + z * 4 + local_y * 16;
                        let biome = *remap
                            .get(saved_palette.indices[source] as usize)
                            .context("invalid saved biome palette index")?;
                        let target = (z * 4 + x) * quart_height + section_index * 4 + local_y;
                        indices[target] = biome;
                    }
                }
            }
        }
        Self::from_palette(
            [saved.position.x, saved.position.z],
            seed,
            min_y,
            height,
            palette,
            indices,
        )
    }

    /// Construct from decoded saved biome IDs in Z, X, Y order. The caller
    /// supplies the saved world's seed and ensures IDs match its active packs.
    pub fn from_values(
        chunk: [i32; 2],
        seed: i64,
        min_y: i32,
        height: i32,
        values: Vec<ResourceId>,
    ) -> Result<Self> {
        ensure!(
            height > 0
                && min_y % 16 == 0
                && height % 16 == 0
                && min_y.checked_add(height).is_some(),
            "invalid biome height range"
        );
        let expected = usize::try_from(height / 4)?
            .checked_mul(16)
            .context("biome volume size overflow")?;
        ensure!(values.len() == expected, "invalid biome volume length");
        let mut palette = Vec::new();
        let mut palette_index = BTreeMap::new();
        let mut indices = Vec::with_capacity(values.len());
        for biome in values {
            let index = if let Some(&index) = palette_index.get(&biome) {
                index
            } else {
                let index = palette.len();
                palette_index.insert(biome.clone(), index);
                palette.push(biome);
                index
            };
            indices.push(index);
        }
        Self::from_palette(chunk, seed, min_y, height, palette, indices)
    }
    fn from_palette(
        chunk: [i32; 2],
        seed: i64,
        min_y: i32,
        height: i32,
        palette: Vec<ResourceId>,
        indices: Vec<usize>,
    ) -> Result<Self> {
        ensure!(
            height > 0
                && min_y % 16 == 0
                && height % 16 == 0
                && min_y.checked_add(height).is_some(),
            "invalid biome height range"
        );
        let expected = usize::try_from(height / 4)?
            .checked_mul(16)
            .context("biome volume size overflow")?;
        ensure!(
            indices.len() == expected && indices.iter().all(|&index| index < palette.len()),
            "invalid biome palette volume"
        );
        Ok(Self {
            chunk,
            seed,
            min_y,
            height,
            palette,
            indices,
            expanded: OnceLock::new(),
        })
    }
    pub fn chunk_position(&self) -> [i32; 2] {
        self.chunk
    }
    pub fn min_y(&self) -> i32 {
        self.min_y
    }
    pub fn height(&self) -> i32 {
        self.height
    }
    /// Return the complete Z, X, Y view, expanding it on first use.
    pub fn values(&self) -> &[ResourceId] {
        self.expanded.get_or_init(|| {
            self.indices
                .iter()
                .map(|&index| self.palette[index].clone())
                .collect()
        })
    }
    fn value_at_index(&self, index: usize) -> Option<&ResourceId> {
        self.palette.get(*self.indices.get(index)?)
    }
    fn at(&self, quart: IVec3) -> Option<&ResourceId> {
        if quart.x.div_euclid(4) != self.chunk[0] || quart.z.div_euclid(4) != self.chunk[1] {
            return None;
        }
        let min = self.min_y.div_euclid(4);
        let height = self.height / 4;
        let y = quart.y.clamp(min, min + height - 1) - min;
        let x = quart.x.rem_euclid(4) as usize;
        let z = quart.z.rem_euclid(4) as usize;
        self.value_at_index((z * 4 + x) * height as usize + y as usize)
    }
}

/// Biome chunks actually generated or loaded for the surrounding region.
/// All entries must come from the same active data packs as the generator.
#[derive(Clone)]
pub struct BiomeNeighborhood {
    seed: i64,
    zoom_seed: i64,
    min_y: i32,
    height: i32,
    chunks: BTreeMap<[i32; 2], Arc<QuartBiomeChunk>>,
}

/// Selected decoration features for one chunk. Structure placements still
/// have to run before the corresponding feature step.
pub struct DecorationPlan<'a> {
    origin: [i32; 3],
    decoration_seed: i64,
    features: Vec<SelectedFeature<'a>>,
    schedule: &'a FeatureSchedule,
    biomes: &'a BiomeNeighborhood,
    generator_min_y: i32,
    generator_height: i32,
    sea_level: i32,
}

/// Indices into the referenced-structure plan and selected-feature list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecorationAction {
    Structure(usize),
    Feature(usize),
}

fn ordered_decoration_actions(
    structures: &[(i32, i32)],
    features: &[(i32, i32)],
) -> Result<Vec<DecorationAction>> {
    for entries in [structures, features] {
        ensure!(
            entries.iter().all(|&(step, index)| step >= 0 && index >= 0),
            "negative decoration index"
        );
        ensure!(
            entries.windows(2).all(|pair| pair[0] < pair[1]),
            "decoration entries are not strictly ordered"
        );
    }
    let mut output = Vec::with_capacity(structures.len() + features.len());
    let (mut s, mut f) = (0, 0);
    while s < structures.len() || f < features.len() {
        if s < structures.len() && (f == features.len() || structures[s].0 <= features[f].0) {
            output.push(DecorationAction::Structure(s));
            s += 1;
        } else {
            output.push(DecorationAction::Feature(f));
            f += 1;
        }
    }
    Ok(output)
}

impl DecorationPlan<'_> {
    pub fn origin(&self) -> [i32; 3] {
        self.origin
    }
    pub fn decoration_seed(&self) -> i64 {
        self.decoration_seed
    }
    pub fn features(&self) -> &[SelectedFeature<'_>] {
        &self.features
    }
    /// Java reseeds the shared decoration RNG for every selected feature.
    pub fn feature_random(&self, feature: &SelectedFeature<'_>) -> DecorationRandom {
        let mut random = DecorationRandom::new(0);
        random.set_feature_seed(self.decoration_seed, feature.index, feature.step);
        random
    }

    /// Java places all referenced structures before selected features in each
    /// decoration step, retaining their separate registry-derived seed indices.
    pub fn actions_with_structures(
        &self,
        structures: &[structure_batch::PlannedStructureDecoration<'_>],
    ) -> Result<Vec<DecorationAction>> {
        ensure!(
            structures
                .iter()
                .all(|structure| !structure.starts.is_empty()),
            "planned structure has no starts"
        );
        let structures = structures
            .iter()
            .map(|structure| (structure.entry.step, structure.entry.index))
            .collect::<Vec<_>>();
        let features = self
            .features
            .iter()
            .map(|feature| (feature.step, feature.index))
            .collect::<Vec<_>>();
        ordered_decoration_actions(&structures, &features)
    }

    /// Interleave a complete mixed structure plan with the selected features.
    pub fn actions_with_mixed_structures(
        &self,
        structures: &[structure_batch::PlannedMixedStructureDecoration<'_>],
    ) -> Result<Vec<DecorationAction>> {
        ensure!(
            structures
                .iter()
                .all(|structure| !structure.starts.is_empty()),
            "planned structure has no starts"
        );
        let structures = structures
            .iter()
            .map(|structure| (structure.entry.step, structure.entry.index))
            .collect::<Vec<_>>();
        let features = self
            .features
            .iter()
            .map(|feature| (feature.step, feature.index))
            .collect::<Vec<_>>();
        ordered_decoration_actions(&structures, &features)
    }
}
impl BiomeNeighborhood {
    pub fn new(seed: i64, min_y: i32, height: i32) -> Result<Self> {
        ensure!(
            height > 0
                && min_y % 16 == 0
                && height % 16 == 0
                && min_y.checked_add(height).is_some(),
            "invalid biome height range"
        );
        Ok(Self {
            seed,
            zoom_seed: obfuscate_seed(seed),
            min_y,
            height,
            chunks: BTreeMap::new(),
        })
    }
    pub fn insert(&mut self, chunk: Arc<QuartBiomeChunk>) -> Result<()> {
        ensure!(
            chunk.seed == self.seed && chunk.min_y == self.min_y && chunk.height == self.height,
            "biome chunk seed or height does not match the region"
        );
        ensure!(
            !self.chunks.contains_key(&chunk.chunk),
            "duplicate biome chunk"
        );
        self.chunks.insert(chunk.chunk, chunk);
        Ok(())
    }
    pub fn chunk(&self, position: [i32; 2]) -> Option<&Arc<QuartBiomeChunk>> {
        self.chunks.get(&position)
    }
    fn validate(&self, center: [i32; 2], seed: i64, min_y: i32, height: i32) -> Result<()> {
        ensure!(
            self.seed == seed && self.min_y == min_y && self.height == height,
            "biome neighborhood does not match generator"
        );
        for dz in -1i32..=1 {
            for dx in -1i32..=1 {
                let x = center[0]
                    .checked_add(dx)
                    .context("neighbor chunk X overflow")?;
                let z = center[1]
                    .checked_add(dz)
                    .context("neighbor chunk Z overflow")?;
                ensure!(
                    self.chunks.contains_key(&[x, z]),
                    "missing biome neighbor {x},{z}"
                );
            }
        }
        Ok(())
    }
    /// Apply Java's seeded biome zoom and clamp the selected quart Y.
    pub fn biome_at_block(&self, x: i32, y: i32, z: i32) -> Result<&ResourceId> {
        let quart = quart_position(self.zoom_seed, IVec3::new(x, y, z));
        self.biome_at_quart(quart)
    }

    fn biome_at_quart(&self, quart: IVec3) -> Result<&ResourceId> {
        let key = [quart.x.div_euclid(4), quart.z.div_euclid(4)];
        self.chunks
            .get(&key)
            .with_context(|| format!("missing biome neighbor {},{}", key[0], key[1]))?
            .at(quart)
            .context("biome coordinate missing from neighbor")
    }

    /// Direct noise-biome lookup, without the seeded block-biome zoom.
    pub fn noise_biome_at_block(&self, x: i32, y: i32, z: i32) -> Result<&ResourceId> {
        let quart = IVec3::new(x.div_euclid(4), y.div_euclid(4), z.div_euclid(4));
        let key = [quart.x.div_euclid(4), quart.z.div_euclid(4)];
        self.chunks
            .get(&key)
            .with_context(|| format!("missing biome neighbor {},{}", key[0], key[1]))?
            .at(quart)
            .context("biome coordinate missing from neighbor")
    }
}

/// A supported structure start, retaining every piece in decoration order.
#[derive(Clone)]
pub enum PreparedStructureStart {
    Simple(SimpleStructureStart),
    OceanRuin(ocean_ruin::PreparedStart),
    Mineshaft(mineshaft::PreparedStart),
    Jigsaw(jigsaw::PreparedStart),
    RuinedPortal(ruined_portal::PreparedStart),
    Shipwreck(shipwreck::PreparedStart),
}

/// Batch-only extension; decoration cannot consume jigsaw pieces yet.
pub(super) enum BatchPreparedStructureStart {
    Supported(PreparedStructureStart),
    Jigsaw(jigsaw::PreparedStart),
    RuinedPortal(ruined_portal::PreparedStart),
    Shipwreck(shipwreck::PreparedStart),
}

/// A generator configured from the dimension's active biome source and noise
/// settings. It must be used with the same data-pack stack throughout its life.
pub struct TerrainGenerator {
    /// Identifies generators compiled together from one immutable input stack.
    pair_identity: Arc<()>,
    noise: NoiseStageGenerator,
    spawn_target: Option<Value>,
    disable_mob_generation: Option<bool>,
    structure_context: bool,
    source: BiomeSource,
    possible_biomes: std::collections::BTreeSet<ResourceId>,
    possible_biomes_ordered: Vec<ResourceId>,
    surface: SurfaceRule,
    seed: i64,
    min_y: i32,
    height: i32,
}

struct StructureStartEnvironment<'a> {
    noise: &'a NoiseStageGenerator,
    evaluator: &'a mut DensityEvaluator,
    biome_rules: &'a native_resources::structure_biomes::StructureBiomes,
    structure: &'a ResourceId,
    column_source: BiomeSource,
    point_source: BiomeSource,
    climate: Option<ClimateVolume>,
    columns: &'a mut HashMap<[i32; 2], BaseNoiseColumn>,
    flags: &'a [BlockHeightFlags; 4],
    min_y: i32,
    max_y: i32,
}
impl StartEnvironment for StructureStartEnvironment<'_> {
    fn vertical_bounds(&self) -> (i32, i32) {
        (self.min_y, self.max_y)
    }
    fn sea_level(&self) -> i32 {
        self.noise.sea_level()
    }
    fn first_occupied_height(&mut self, x: i32, z: i32, map: Heightmap) -> Result<i32> {
        if !self.columns.contains_key(&[x, z]) {
            self.columns
                .insert([x, z], self.noise.base_column(self.evaluator, x, z)?);
        }
        self.columns[&[x, z]].first_occupied_height(self.min_y, |material| {
            let index = match material {
                NoiseMaterial::DefaultBlock => 0,
                NoiseMaterial::DefaultFluid => 1,
                NoiseMaterial::Lava => 2,
                NoiseMaterial::Air => 3,
            };
            let flags = self.flags[index];
            Ok(match map {
                Heightmap::WorldSurface => !flags.is_air,
                Heightmap::OceanFloor => flags.blocks_motion,
            })
        })
    }
    fn biome_allowed(&mut self, quart: [i32; 3], query: BiomeQuery) -> Result<bool> {
        let biome = match query {
            BiomeQuery::Point => {
                self.point_source
                    .sample_quart(self.noise.router(), self.evaluator, quart)
            }
            BiomeQuery::Column if self.column_source.uses_bulk_climate() => {
                if self.climate.is_none() {
                    let first = self
                        .min_y
                        .checked_sub(1)
                        .context("biome column minimum overflow")?
                        .div_euclid(4);
                    let last = self.max_y.div_euclid(4);
                    self.climate = Some(ClimateVolume::sample(
                        self.noise.router(),
                        self.evaluator,
                        [quart[0], first, quart[2]],
                        [1, u32::try_from(last - first + 1)?, 1],
                    )?);
                }
                self.climate
                    .as_ref()
                    .unwrap()
                    .select(&mut self.column_source, quart)?
            }
            BiomeQuery::Column => {
                self.column_source
                    .sample_quart(self.noise.router(), self.evaluator, quart)
            }
        };
        self.biome_rules.permits(self.structure, biome)
    }
}

impl native_resources::ruined_portal::PortalEnvironment for StructureStartEnvironment<'_> {
    fn heightmap_opaque(&mut self, [x, y, z]: [i32; 3], map: Heightmap) -> Result<bool> {
        if !self.columns.contains_key(&[x, z]) {
            self.columns
                .insert([x, z], self.noise.base_column(self.evaluator, x, z)?);
        }
        let column = &self.columns[&[x, z]];
        let Some(index) = y
            .checked_sub(column.min_y())
            .and_then(|i| usize::try_from(i).ok())
        else {
            return Ok(false);
        };
        let Some(&material) = column.materials().get(index) else {
            return Ok(false);
        };
        let index = match material {
            NoiseMaterial::DefaultBlock => 0,
            NoiseMaterial::DefaultFluid => 1,
            NoiseMaterial::Lava => 2,
            NoiseMaterial::Air => 3,
        };
        let flags = self.flags[index];
        Ok(match map {
            Heightmap::WorldSurface => !flags.is_air,
            Heightmap::OceanFloor => flags.blocks_motion,
        })
    }
}

impl ruined_portal::PortalStartEnvironment for StructureStartEnvironment<'_> {
    fn cold_enough_to_snow(
        &mut self,
        provider: &mut impl ResourceProvider,
        position: [i32; 3],
    ) -> Result<bool> {
        let biome = self.point_source.sample_quart(
            self.noise.router(),
            self.evaluator,
            position.map(|value| value.div_euclid(4)),
        );
        let id = format!("{}:{}", biome.namespace, biome.path);
        let climate = native_resources::biome_climate::BiomeClimate::load_world(provider, &id)?
            .with_context(|| format!("portal biome climate {id} is missing"))?;
        Ok(climate.cold_enough_to_snow(
            position[0],
            position[1],
            position[2],
            self.noise.sea_level(),
        ))
    }
}

impl mineshaft::MineshaftEnvironment for StructureStartEnvironment<'_> {
    fn generator_min_y(&self) -> i32 {
        self.noise.router().min_y
    }
}

impl jigsaw::Environment for StructureStartEnvironment<'_> {
    fn dimension_bounds(&self) -> (i32, i32) {
        (self.min_y, self.max_y)
    }

    fn height_context(&self) -> native_resources::height_provider::HeightContext {
        native_resources::height_provider::HeightContext {
            min_y: self.min_y.max(self.noise.router().min_y),
            height: (self.max_y - self.min_y + 1).min(self.noise.router().height),
            sea_level: self.noise.sea_level(),
        }
    }

    fn biome_allowed(&mut self, quart: [i32; 3], query: BiomeQuery) -> Result<bool> {
        StartEnvironment::biome_allowed(self, quart, query)
    }

    fn first_free_height(
        &mut self,
        x: i32,
        z: i32,
        map: native_resources::jigsaw_placement::StartHeightmap,
    ) -> Result<i32> {
        use native_resources::jigsaw_placement::StartHeightmap;
        if !self.columns.contains_key(&[x, z]) {
            self.columns
                .insert([x, z], self.noise.base_column(self.evaluator, x, z)?);
        }
        self.columns[&[x, z]]
            .first_occupied_height(self.min_y, |material| {
                let index = match material {
                    NoiseMaterial::DefaultBlock => 0,
                    NoiseMaterial::DefaultFluid => 1,
                    NoiseMaterial::Lava => 2,
                    NoiseMaterial::Air => 3,
                };
                let flags = self.flags[index];
                Ok(match map {
                    StartHeightmap::WorldSurface | StartHeightmap::WorldSurfaceWg => !flags.is_air,
                    StartHeightmap::OceanFloor | StartHeightmap::OceanFloorWg => {
                        flags.blocks_motion
                    }
                    StartHeightmap::MotionBlocking => flags.blocks_motion || flags.has_fluid,
                    StartHeightmap::MotionBlockingNoLeaves => {
                        flags.blocks_motion_no_leaves || flags.has_fluid
                    }
                })
            })?
            .checked_add(1)
            .context("jigsaw base height overflow")
    }
}

impl TerrainGenerator {
    /// The caller must guarantee no old-chunk blending or structure adjustment.
    /// The dimension must fully contain the noise-settings height range.
    pub fn without_terrain_adjustments(
        provider: &mut impl ResourceProvider,
        definition: &Value,
        seed: i64,
        min_y: i32,
        height: i32,
    ) -> Result<Self> {
        Self::build(provider, definition, seed, min_y, height, false)
    }
    /// Compile a generator accepting per-chunk structure contexts. Old-chunk blending is absent.
    pub fn with_structure_context(
        provider: &mut impl ResourceProvider,
        definition: &Value,
        seed: i64,
        min_y: i32,
        height: i32,
    ) -> Result<Self> {
        Self::build(provider, definition, seed, min_y, height, true)
    }
    /// Compile independent structure and terrain generators from the same
    /// immutable resource stack. Their biome caches can advance independently.
    pub fn paired_with_structure_context(
        provider: &mut impl ResourceProvider,
        definition: &Value,
        seed: i64,
        min_y: i32,
        height: i32,
    ) -> Result<(Self, Self)> {
        let first = Self::with_structure_context(provider, definition, seed, min_y, height)?;
        let mut second = Self::with_structure_context(provider, definition, seed, min_y, height)?;
        second.pair_identity = Arc::clone(&first.pair_identity);
        Ok((first, second))
    }
    fn build(
        provider: &mut impl ResourceProvider,
        definition: &Value,
        seed: i64,
        min_y: i32,
        height: i32,
        structure_context: bool,
    ) -> Result<Self> {
        let kind = ResourceId::parse(
            definition
                .get("type")
                .and_then(Value::as_str)
                .context("missing chunk generator type")?,
        )?;
        ensure!(
            kind.namespace == "minecraft" && kind.path == "noise",
            "unsupported chunk generator"
        );
        let source = BiomeSource::load(
            provider,
            definition
                .get("biome_source")
                .context("missing biome source")?,
        )?;
        let settings = definition
            .get("settings")
            .context("missing noise settings")?;
        let bytes = if let Some(name) = settings.as_str() {
            let id = ResourceId::parse(name)?;
            let path = format!(
                "data/{}/worldgen/noise_settings/{}.json",
                id.namespace, id.path
            );
            provider
                .read_data(&path)?
                .with_context(|| format!("missing noise settings {name}"))?
        } else {
            serde_json::to_vec(settings)?
        };
        let parsed: Value = serde_json::from_slice(&bytes).context("invalid noise settings")?;
        let disable_mob_generation = parsed
            .get("disable_mob_generation")
            .map(|value| {
                value
                    .as_bool()
                    .context("disable_mob_generation must be boolean")
            })
            .transpose()?;
        let mut compiler = SurfaceRuleCompiler::new(provider);
        let surface = compiler.compile(
            parsed
                .get("material_rule")
                .context("missing surface material rule")?,
        )?;
        drop(compiler);
        let noise = if structure_context {
            NoiseStageGenerator::from_json_with_structure_context(provider, &bytes, seed)?
        } else {
            NoiseStageGenerator::from_json_without_terrain_adjustments(provider, &bytes, seed)?
        };
        let end = min_y
            .checked_add(height)
            .context("dimension height overflow")?;
        let noise_end = noise
            .router()
            .min_y
            .checked_add(noise.router().height)
            .context("noise height overflow")?;
        ensure!(
            height > 0
                && height % 16 == 0
                && min_y % 16 == 0
                && noise.router().height > 0
                && min_y <= noise.router().min_y
                && end >= noise_end
                && height <= 4096,
            "dimension must fully contain the noise height range"
        );
        let possible_biomes = source.possible_biomes();
        let possible_biomes_ordered = source.possible_biomes_in_order();
        Ok(Self {
            pair_identity: Arc::new(()),
            noise,
            spawn_target: parsed.get("spawn_target").cloned(),
            disable_mob_generation,
            structure_context,
            source,
            possible_biomes,
            possible_biomes_ordered,
            surface,
            seed,
            min_y,
            height,
        })
    }
    pub fn min_y(&self) -> i32 {
        self.min_y
    }
    pub fn height(&self) -> i32 {
        self.height
    }
    /// NoiseBasedChunkGenerator inherits ChunkGenerator's fixed spawn height.
    pub fn spawn_height(&self) -> i32 {
        64
    }
    pub fn sea_level(&self) -> i32 {
        self.noise.sea_level()
    }
    /// Absent in incomplete synthetic settings; Java requires this field.
    pub fn disable_mob_generation(&self) -> Option<bool> {
        self.disable_mob_generation
    }
    /// Create the random source for one new WorldGenRegion centered on this
    /// chunk. Reuse it throughout that region's generation step.
    pub fn region_random(
        &self,
        chunk: native_world::loaded::ChunkPos,
    ) -> native_resources::worldgen_region_random::RegionRandom {
        native_resources::worldgen_region_random::RegionRandom::new(
            self.seed,
            self.noise.router().random,
            chunk.x,
            chunk.z,
        )
    }
    /// Compute the initial origin with the same immutable data-pack stack
    /// used to build this generator, before requesting generated chunks.
    pub fn spawn_origin(&self, provider: &mut impl ResourceProvider) -> Result<[i32; 2]> {
        let target = self
            .spawn_target
            .as_ref()
            .context("noise settings have no spawn_target")?;
        let compiled = native_resources::spawn_origin::NoiseSpawnTargets::compile(
            provider,
            target,
            self.seed,
            self.noise.router().random,
        )?;
        Ok(compiled.origin_chunk(&mut DensityEvaluator::default()))
    }
    pub fn biome_neighborhood(&self) -> Result<BiomeNeighborhood> {
        BiomeNeighborhood::new(self.seed, self.min_y(), self.height())
    }
    /// Complete set of biome IDs exposed by this generator's biome source.
    pub fn possible_biomes(&self) -> &std::collections::BTreeSet<ResourceId> {
        &self.possible_biomes
    }
    /// Compile the generator's global decoration order from the active biome
    /// data and validated placed-feature registry, preserving source order.
    pub fn feature_schedule(
        &self,
        provider: &mut impl ResourceProvider,
        registry: &std::collections::BTreeSet<ResourceId>,
    ) -> Result<native_resources::feature_order::FeatureSchedule> {
        native_resources::feature_order::FeatureSchedule::load(
            provider,
            &self.possible_biomes_ordered,
            registry,
        )
    }
    /// Prepare Java's feature subset from all biome cells in the 3x3 chunk
    /// neighborhood. The schedule and biome chunks must use the same active
    /// packs and generator settings; source order and bounds are checked here.
    pub fn decoration_plan<'a>(
        &self,
        schedule: &'a FeatureSchedule,
        neighborhood: &'a BiomeNeighborhood,
        target: [i32; 2],
    ) -> Result<DecorationPlan<'a>> {
        ensure!(
            schedule.possible_biomes() == self.possible_biomes_ordered,
            "feature schedule uses a different biome source"
        );
        neighborhood.validate(target, self.seed, self.min_y, self.height)?;
        let mut present = std::collections::BTreeSet::new();
        for dz in -1..=1 {
            for dx in -1..=1 {
                let key = [
                    target[0].checked_add(dx).context("neighbor X overflow")?,
                    target[1].checked_add(dz).context("neighbor Z overflow")?,
                ];
                present.extend(neighborhood.chunks[&key].palette.iter());
            }
        }
        let origin = [
            target[0].checked_mul(16).context("decoration X overflow")?,
            self.min_y,
            target[1].checked_mul(16).context("decoration Z overflow")?,
        ];
        let mut random = DecorationRandom::new(0);
        let decoration_seed = random.set_decoration_seed(self.seed, origin[0], origin[2]);
        Ok(DecorationPlan {
            origin,
            decoration_seed,
            features: schedule.select(present),
            schedule,
            biomes: neighborhood,
            generator_min_y: self.noise.router().min_y,
            generator_height: self.noise.router().height,
            sea_level: self.noise.sea_level(),
        })
    }
    /// Check a set's candidate chunk after the biome-source filter, including
    /// concentric rings and exclusion references. This does not generate starts.
    pub fn is_structure_candidate<P: ResourceProvider>(
        &self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut native_resources::structure_placement::StructureSetCache,
        biome_rules: &native_resources::structure_biomes::StructureBiomes,
        id: &ResourceId,
        chunk: [i32; 2],
    ) -> Result<bool> {
        cache.is_structure_chunk_for_biomes_with_rings(
            provider,
            biome_rules,
            &self.possible_biomes,
            id,
            self.seed,
            chunk,
            |provider, _, placement| {
                self.concentric_structure_positions(provider, evaluator, placement)
            },
        )
    }
    /// Select one set entry and invoke its start generator in Java's order.
    /// Structure-specific generation must still implement its own biome and
    /// height checks; an unsupported type must return an error.
    #[allow(clippy::too_many_arguments)]
    pub fn try_generate_structure_set<P: ResourceProvider, T>(
        &self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut native_resources::structure_placement::StructureSetCache,
        biome_rules: &native_resources::structure_biomes::StructureBiomes,
        id: &ResourceId,
        chunk: [i32; 2],
        existing: impl FnMut(&ResourceId) -> Result<bool>,
        generate: impl FnMut(
            &mut P,
            &native_resources::structure_placement::StructureEntry,
        ) -> Result<Option<T>>,
    ) -> Result<native_resources::structure_placement::StructureSetStart<T>> {
        cache.try_generate_start(
            provider,
            biome_rules,
            &self.possible_biomes,
            id,
            self.seed,
            chunk,
            existing,
            generate,
            |provider, _, placement| {
                self.concentric_structure_positions(provider, evaluator, placement)
            },
        )
    }
    /// Prepare jigsaw starts after structure-set selection using the active
    /// biome source and unadjusted terrain. This does not place or save pieces.
    #[allow(clippy::too_many_arguments)]
    pub fn try_generate_jigsaw_structure_set<P: ResourceProvider>(
        &self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut native_resources::structure_placement::StructureSetCache,
        biome_rules: &native_resources::structure_biomes::StructureBiomes,
        id: &ResourceId,
        chunk: [i32; 2],
        existing: impl FnMut(&ResourceId) -> Result<bool>,
        mut classify: impl FnMut(&Value) -> Result<BlockHeightFlags>,
    ) -> Result<native_resources::structure_placement::StructureSetStart<jigsaw::PreparedStart>>
    {
        let mut columns = HashMap::new();
        let mut structure_evaluator = DensityEvaluator::default();
        let mut flags = None;
        let max_y = self
            .min_y
            .checked_add(self.height - 1)
            .context("dimension height overflow")?;
        self.try_generate_structure_set(
            provider,
            evaluator,
            cache,
            biome_rules,
            id,
            chunk,
            existing,
            |provider, entry| {
                let path = format!(
                    "data/{}/worldgen/structure/{}.json",
                    entry.id.namespace, entry.id.path
                );
                let bytes = provider
                    .read_data(&path)?
                    .with_context(|| format!("missing structure {path}"))?;
                let definition: Value = serde_json::from_slice(&bytes)
                    .with_context(|| format!("invalid structure {path}"))?;
                if flags.is_none() {
                    flags = Some([
                        classify(self.noise.default_block())?,
                        classify(self.noise.default_fluid())?,
                        classify(&serde_json::json!("minecraft:lava"))?,
                        classify(&serde_json::json!("minecraft:air"))?,
                    ]);
                }
                let mut env = StructureStartEnvironment {
                    noise: &self.noise,
                    evaluator: &mut structure_evaluator,
                    biome_rules,
                    structure: &entry.id,
                    column_source: self.source.fresh_sampler(),
                    point_source: self.source.fresh_sampler(),
                    climate: None,
                    columns: &mut columns,
                    flags: flags.as_ref().unwrap(),
                    min_y: self.min_y,
                    max_y,
                };
                jigsaw::PreparedStart::generate(provider, &definition, &mut env, self.seed, chunk)
                    .with_context(|| format!("in structure {path}"))
            },
        )
    }

    /// Select and prepare a shipwreck start using the active biome source,
    /// base terrain and data-pack templates. Placement and saving are separate.
    #[allow(clippy::too_many_arguments)]
    pub fn try_generate_shipwreck_structure_set<P: ResourceProvider>(
        &self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut native_resources::structure_placement::StructureSetCache,
        biome_rules: &native_resources::structure_biomes::StructureBiomes,
        id: &ResourceId,
        chunk: [i32; 2],
        existing: impl FnMut(&ResourceId) -> Result<bool>,
        mut classify: impl FnMut(&Value) -> Result<BlockHeightFlags>,
    ) -> Result<native_resources::structure_placement::StructureSetStart<shipwreck::PreparedStart>>
    {
        let mut columns = HashMap::new();
        let mut structure_evaluator = DensityEvaluator::default();
        let mut flags = None;
        let max_y = self
            .min_y
            .checked_add(self.height - 1)
            .context("dimension height overflow")?;
        self.try_generate_structure_set(
            provider,
            evaluator,
            cache,
            biome_rules,
            id,
            chunk,
            existing,
            |provider, entry| {
                let path = format!(
                    "data/{}/worldgen/structure/{}.json",
                    entry.id.namespace, entry.id.path
                );
                let bytes = provider
                    .read_data(&path)?
                    .with_context(|| format!("missing structure {path}"))?;
                let definition: Value = serde_json::from_slice(&bytes)
                    .with_context(|| format!("invalid structure {path}"))?;
                if flags.is_none() {
                    flags = Some([
                        classify(self.noise.default_block())?,
                        classify(self.noise.default_fluid())?,
                        classify(&serde_json::json!("minecraft:lava"))?,
                        classify(&serde_json::json!("minecraft:air"))?,
                    ]);
                }
                let mut env = StructureStartEnvironment {
                    noise: &self.noise,
                    evaluator: &mut structure_evaluator,
                    biome_rules,
                    structure: &entry.id,
                    column_source: self.source.fresh_sampler(),
                    point_source: self.source.fresh_sampler(),
                    climate: None,
                    columns: &mut columns,
                    flags: flags.as_ref().unwrap(),
                    min_y: self.min_y,
                    max_y,
                };
                shipwreck::PreparedStart::generate(
                    provider,
                    &definition,
                    &mut env,
                    self.seed,
                    chunk,
                )
                .with_context(|| format!("in structure {path}"))
            },
        )
    }

    /// Attempt the supported simple structure types using this generator's
    /// unadjusted base heights and noise-biome source. Other structure types
    /// return an error, so they cannot silently lose their generation attempt.
    /// The caller resolves air and heightmap tags from the active block registry.
    #[allow(clippy::too_many_arguments)]
    pub fn try_generate_simple_structure_set<P: ResourceProvider>(
        &self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut native_resources::structure_placement::StructureSetCache,
        biome_rules: &native_resources::structure_biomes::StructureBiomes,
        id: &ResourceId,
        chunk: [i32; 2],
        existing: impl FnMut(&ResourceId) -> Result<bool>,
        classify: impl FnMut(&Value) -> Result<BlockHeightFlags>,
    ) -> Result<native_resources::structure_placement::StructureSetStart<SimpleStructureStart>>
    {
        use native_resources::structure_placement::StructureSetStart;
        Ok(
            match self.try_generate_supported_structure_set_impl(
                provider,
                evaluator,
                cache,
                biome_rules,
                id,
                chunk,
                existing,
                classify,
                false,
                false,
            )? {
                StructureSetStart::Existing => StructureSetStart::Existing,
                StructureSetStart::NotCandidate => StructureSetStart::NotCandidate,
                StructureSetStart::Rejected => StructureSetStart::Rejected,
                StructureSetStart::Generated {
                    structure,
                    start:
                        BatchPreparedStructureStart::Supported(PreparedStructureStart::Simple(start)),
                } => StructureSetStart::Generated { structure, start },
                StructureSetStart::Generated {
                    start:
                        BatchPreparedStructureStart::Supported(
                            PreparedStructureStart::OceanRuin(_)
                            | PreparedStructureStart::Mineshaft(_)
                            | PreparedStructureStart::Jigsaw(_)
                            | PreparedStructureStart::RuinedPortal(_)
                            | PreparedStructureStart::Shipwreck(_),
                        )
                        | BatchPreparedStructureStart::Jigsaw(_)
                        | BatchPreparedStructureStart::RuinedPortal(_)
                        | BatchPreparedStructureStart::Shipwreck(_),
                    ..
                } => unreachable!("ocean ruins are disabled"),
            },
        )
    }

    /// Generate supported simple and ocean-ruin starts after normal structure
    /// set selection. Other eligible types still fail rather than disappear.
    #[allow(clippy::too_many_arguments)]
    pub fn try_generate_supported_structure_set<P: ResourceProvider>(
        &self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut native_resources::structure_placement::StructureSetCache,
        biome_rules: &native_resources::structure_biomes::StructureBiomes,
        id: &ResourceId,
        chunk: [i32; 2],
        existing: impl FnMut(&ResourceId) -> Result<bool>,
        classify: impl FnMut(&Value) -> Result<BlockHeightFlags>,
    ) -> Result<native_resources::structure_placement::StructureSetStart<PreparedStructureStart>>
    {
        use native_resources::structure_placement::StructureSetStart;
        Ok(
            match self.try_generate_supported_structure_set_impl(
                provider,
                evaluator,
                cache,
                biome_rules,
                id,
                chunk,
                existing,
                classify,
                true,
                false,
            )? {
                StructureSetStart::Existing => StructureSetStart::Existing,
                StructureSetStart::NotCandidate => StructureSetStart::NotCandidate,
                StructureSetStart::Rejected => StructureSetStart::Rejected,
                StructureSetStart::Generated {
                    structure,
                    start: BatchPreparedStructureStart::Supported(start),
                } => StructureSetStart::Generated { structure, start },
                StructureSetStart::Generated {
                    start:
                        BatchPreparedStructureStart::Jigsaw(_)
                        | BatchPreparedStructureStart::RuinedPortal(_)
                        | BatchPreparedStructureStart::Shipwreck(_),
                    ..
                } => unreachable!("jigsaws are disabled"),
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn try_generate_batch_structure_set<P: ResourceProvider>(
        &self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut native_resources::structure_placement::StructureSetCache,
        biome_rules: &native_resources::structure_biomes::StructureBiomes,
        id: &ResourceId,
        chunk: [i32; 2],
        existing: impl FnMut(&ResourceId) -> Result<bool>,
        classify: impl FnMut(&Value) -> Result<BlockHeightFlags>,
    ) -> Result<native_resources::structure_placement::StructureSetStart<BatchPreparedStructureStart>>
    {
        self.try_generate_supported_structure_set_impl(
            provider,
            evaluator,
            cache,
            biome_rules,
            id,
            chunk,
            existing,
            classify,
            true,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn try_generate_supported_structure_set_impl<P: ResourceProvider>(
        &self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut native_resources::structure_placement::StructureSetCache,
        biome_rules: &native_resources::structure_biomes::StructureBiomes,
        id: &ResourceId,
        chunk: [i32; 2],
        existing: impl FnMut(&ResourceId) -> Result<bool>,
        mut classify: impl FnMut(&Value) -> Result<BlockHeightFlags>,
        ocean_ruins: bool,
        jigsaws: bool,
    ) -> Result<native_resources::structure_placement::StructureSetStart<BatchPreparedStructureStart>>
    {
        let mut columns = HashMap::new();
        let mut structure_evaluator = DensityEvaluator::default();
        let mut flags = None;
        let max_y = self
            .min_y
            .checked_add(self.height - 1)
            .context("dimension height overflow")?;
        self.try_generate_structure_set(
            provider,
            evaluator,
            cache,
            biome_rules,
            id,
            chunk,
            existing,
            |provider, entry| {
                let path = format!(
                    "data/{}/worldgen/structure/{}.json",
                    entry.id.namespace, entry.id.path
                );
                let bytes = provider
                    .read_data(&path)?
                    .with_context(|| format!("missing structure {path}"))?;
                let definition: Value = serde_json::from_slice(&bytes)
                    .with_context(|| format!("invalid structure {path}"))?;
                let center_heightmap =
                    native_resources::structure_start::structure_center_precheck_heightmap(
                        &definition,
                    )
                    .with_context(|| format!("in structure {path}"))?;
                let structure_type = ResourceId::parse(
                    definition
                        .get("type")
                        .and_then(Value::as_str)
                        .context("missing structure type")?,
                )?;
                let mineshaft = ocean_ruins
                    && structure_type.namespace == "minecraft"
                    && structure_type.path == "mineshaft";
                let monument = structure_type.namespace == "minecraft"
                    && structure_type.path == "ocean_monument";
                let ruined_portal = structure_type.namespace == "minecraft"
                    && structure_type.path == "ruined_portal";
                let woodland_mansion = structure_type.namespace == "minecraft"
                    && structure_type.path == "woodland_mansion";
                let jigsaw = jigsaws
                    && structure_type.namespace == "minecraft"
                    && structure_type.path == "jigsaw";
                let shipwreck = jigsaws
                    && structure_type.namespace == "minecraft"
                    && structure_type.path == "shipwreck";
                let structure = if center_heightmap.is_none()
                    && !mineshaft
                    && !jigsaw
                    && !monument
                    && !ruined_portal
                    && !woodland_mansion
                    && !shipwreck
                {
                    Some(
                        SimpleStructure::decode(&definition)
                            .with_context(|| format!("in structure {path}"))?,
                    )
                } else {
                    None
                };
                if flags.is_none() {
                    flags = Some([
                        classify(self.noise.default_block())?,
                        classify(self.noise.default_fluid())?,
                        classify(&serde_json::json!("minecraft:lava"))?,
                        classify(&serde_json::json!("minecraft:air"))?,
                    ]);
                }
                let mut env = StructureStartEnvironment {
                    noise: &self.noise,
                    evaluator: &mut structure_evaluator,
                    biome_rules,
                    structure: &entry.id,
                    column_source: self.source.fresh_sampler(),
                    point_source: self.source.fresh_sampler(),
                    climate: None,
                    columns: &mut columns,
                    flags: flags.as_ref().unwrap(),
                    min_y: self.min_y,
                    max_y,
                };
                if shipwreck {
                    return Ok(shipwreck::PreparedStart::generate(
                        provider,
                        &definition,
                        &mut env,
                        self.seed,
                        chunk,
                    )?
                    .map(BatchPreparedStructureStart::Shipwreck));
                }
                if ruined_portal {
                    let start = ruined_portal::PreparedStart::prepare(
                        provider,
                        &definition,
                        &mut env,
                        self.seed,
                        chunk,
                    )
                    .with_context(|| format!("in structure {path}"))?;
                    if jigsaws {
                        return Ok(start.map(BatchPreparedStructureStart::RuinedPortal));
                    }
                    if start.is_none() {
                        return Ok(None);
                    }
                    anyhow::bail!("ruined portal structure pieces are not yet supported");
                }
                if jigsaw {
                    return Ok(jigsaw::PreparedStart::generate(
                        provider,
                        &definition,
                        &mut env,
                        self.seed,
                        chunk,
                    )?
                    .map(BatchPreparedStructureStart::Jigsaw));
                }
                if mineshaft {
                    return Ok(mineshaft::PreparedStart::generate(
                        &definition,
                        &mut env,
                        self.seed,
                        chunk,
                    )?
                    .map(|start| {
                        BatchPreparedStructureStart::Supported(PreparedStructureStart::Mineshaft(
                            start,
                        ))
                    }));
                }
                if ocean_ruins
                    && structure_type.namespace == "minecraft"
                    && structure_type.path == "ocean_ruin"
                {
                    return Ok(ocean_ruin::PreparedStart::generate(
                        provider,
                        &definition,
                        &mut env,
                        self.seed,
                        chunk,
                    )?
                    .map(|start| {
                        BatchPreparedStructureStart::Supported(PreparedStructureStart::OceanRuin(
                            start,
                        ))
                    }));
                }
                if monument
                    && !native_resources::structure_start::center_biome_column_allows(
                        &mut env, chunk,
                    )?
                {
                    return Ok(None);
                }
                if woodland_mansion {
                    native_resources::structure_start::decode_terrain_adjustment(&definition)
                        .with_context(|| format!("in structure {path}"))?;
                    let x = chunk[0]
                        .checked_mul(16)
                        .and_then(|x| x.checked_add(7))
                        .context("mansion block X overflow")?;
                    let z = chunk[1]
                        .checked_mul(16)
                        .and_then(|z| z.checked_add(7))
                        .context("mansion block Z overflow")?;
                    if !native_resources::structure_start::biome_column_allows(&mut env, [x, z])? {
                        return Ok(None);
                    }
                }
                if let Some(heightmap) = center_heightmap
                    && native_resources::structure_start::center_generation_point(
                        &mut env, chunk, heightmap,
                    )?
                    .is_none()
                {
                    return Ok(None);
                }
                let structure = match structure {
                    Some(structure) => structure,
                    None => SimpleStructure::decode(&definition)
                        .with_context(|| format!("in structure {path}"))?,
                };
                Ok(structure
                    .generate(&mut env, self.seed, chunk)?
                    .map(|start| {
                        BatchPreparedStructureStart::Supported(PreparedStructureStart::Simple(
                            start,
                        ))
                    }))
            },
        )
    }
    /// Resolve concentric-ring candidates against the active biome source.
    /// Per-search history is isolated; as with Java's worker-local climate
    /// cache, exact ties may depend on the prior history of that worker.
    pub fn concentric_structure_positions(
        &self,
        provider: &mut impl ResourceProvider,
        evaluator: &mut DensityEvaluator,
        placement: &native_resources::structure_placement::ConcentricRingsPlacement,
    ) -> Result<Vec<[i32; 2]>> {
        let previous = evaluator.replace_structure_terrain_context(None);
        let result = self.concentric_structure_positions_unadjusted(provider, evaluator, placement);
        evaluator.replace_structure_terrain_context(previous);
        result
    }
    fn concentric_structure_positions_unadjusted(
        &self,
        provider: &mut impl ResourceProvider,
        evaluator: &mut DensityEvaluator,
        placement: &native_resources::structure_placement::ConcentricRingsPlacement,
    ) -> Result<Vec<[i32; 2]>> {
        let selector = placement.preferred_biomes();
        let allowed = native_resources::surface_biomes::SurfaceBiomes::load(
            provider,
            std::slice::from_ref(selector),
        )?;
        let possible = &self.possible_biomes;
        let mut preferred = std::collections::BTreeSet::new();
        for biome in possible {
            if allowed.matches(selector, biome)? {
                preferred.insert(biome.clone());
            }
        }
        let all_preferred = preferred.len() == possible.len();
        if !preferred.is_empty()
            && !all_preferred
            && let Some(positions) = self.parallel_ring_positions(placement, &preferred)
        {
            return Ok(positions);
        }
        let mut source = self.source.fresh_sampler();
        placement.positions_with_search(self.seed, |initial, random| {
            // Empty and universal holder sets do not require climate sampling;
            // the reservoir still consumes the same random draws when universal.
            if preferred.is_empty() {
                return Ok(None);
            }
            source.reset_search_history();
            native_resources::structure_placement::find_ring_biome(initial, random, |quart| {
                if all_preferred {
                    return Ok(true);
                }
                let biome = source.sample_quart(self.noise.router(), evaluator, quart);
                Ok(preferred.contains(biome))
            })
        })
    }

    /// Each Java ring search has a separate RNG and a fresh biome search
    /// history. Keep those boundaries and concatenate results in ring order.
    /// If workers cannot start or fail, the caller uses the serial path.
    fn parallel_ring_positions(
        &self,
        placement: &native_resources::structure_placement::ConcentricRingsPlacement,
        preferred: &BTreeSet<ResourceId>,
    ) -> Option<Vec<[i32; 2]>> {
        use native_resources::structure_placement::find_ring_biome;
        let requests = placement.ring_search_inputs(self.seed);
        let workers = std::thread::available_parallelism().ok()?.get().min(4);
        if workers < 2 || requests.len() < 8 {
            return None;
        }
        let chunk_size = requests.len().div_ceil(workers);
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            let mut spawn_failed = false;
            for chunk in requests.chunks(chunk_size) {
                let mut source = self.source.fresh_sampler();
                let router = self.noise.router();
                match std::thread::Builder::new()
                    .name("worldgen-ring-search".into())
                    .spawn_scoped(scope, move || -> Result<Vec<[i32; 2]>> {
                        let mut evaluator = DensityEvaluator::default();
                        let mut result = Vec::with_capacity(chunk.len());
                        for &(initial, seed) in chunk {
                            source.reset_search_history();
                            let mut random = native_core::random::LegacyRandom::new(seed);
                            let position = find_ring_biome(initial, &mut random, |quart| {
                                Ok(preferred.contains(source.sample_quart(
                                    router,
                                    &mut evaluator,
                                    quart,
                                )))
                            })?
                            .unwrap_or(initial);
                            result.push(position);
                        }
                        Ok(result)
                    }) {
                    Ok(handle) => handles.push(handle),
                    Err(_) => {
                        spawn_failed = true;
                        break;
                    }
                }
            }
            let mut result = Vec::with_capacity(requests.len());
            let mut failed = spawn_failed;
            for handle in handles {
                match handle.join() {
                    Ok(Ok(chunk)) => result.extend(chunk),
                    _ => failed = true,
                }
            }
            (!failed && result.len() == requests.len()).then_some(result)
        })
    }
    /// Call in the same chunk order as the world generator; equal-distance
    /// climate matches reuse the previous lookup, as in the Java thread.
    pub fn generate_biomes(
        &mut self,
        chunk: [i32; 2],
        evaluator: &mut DensityEvaluator,
    ) -> Result<QuartBiomeChunk> {
        let previous = evaluator.replace_structure_terrain_context(None);
        let result = self.generate_biomes_unadjusted(chunk, evaluator);
        evaluator.replace_structure_terrain_context(previous);
        result
    }
    fn generate_biomes_unadjusted(
        &mut self,
        chunk: [i32; 2],
        evaluator: &mut DensityEvaluator,
    ) -> Result<QuartBiomeChunk> {
        let x = chunk[0].checked_mul(4).context("quart X overflow")?;
        let z = chunk[1].checked_mul(4).context("quart Z overflow")?;
        x.checked_add(3).context("quart X overflow")?;
        z.checked_add(3).context("quart Z overflow")?;
        let min_y = self.min_y();
        let height = self.height();
        let min = [x, min_y.div_euclid(4), z];
        let sy = (height / 4) as usize;
        let climate = if self.source.uses_bulk_climate() {
            Some(ClimateVolume::sample(
                self.noise.router(),
                evaluator,
                min,
                [4, sy as u32, 4],
            )?)
        } else {
            None
        };
        let end = self.source.is_end();
        let end_y_independent = end
            && !self
                .noise
                .router()
                .function(native_resources::noise_router::RouterField::Erosion)
                .depends_on_y();
        let mut end_cache = if end {
            vec![None; if end_y_independent { 1 } else { sy }]
        } else {
            Vec::new()
        };
        let mut palette: Vec<ResourceId> = Vec::new();
        let mut palette_lookup = BTreeMap::new();
        let mut indices = vec![usize::MAX; 16 * sy];
        // ChunkAccess walks sections bottom-up, then local X, Y, Z.
        for section in 0..height / 16 {
            for lx in 0..4 {
                for ly in 0..4 {
                    for lz in 0..4 {
                        let y = section * 4 + ly;
                        let point = [x + lx, min[1] + y, z + lz];
                        let biome = if let Some(climate) = &climate {
                            climate
                                .select(&mut self.source, point)
                                .context("climate sample is absent")?
                        } else if end {
                            let index = if end_y_independent { 0 } else { y as usize };
                            if end_cache[index].is_none() {
                                end_cache[index] = Some(
                                    self.source
                                        .sample_quart(self.noise.router(), evaluator, point)
                                        .clone(),
                                );
                            }
                            end_cache[index].as_ref().unwrap()
                        } else {
                            self.source
                                .sample_quart(self.noise.router(), evaluator, point)
                        };
                        let palette_index = match palette_lookup.get(biome) {
                            Some(&index) => index,
                            None => {
                                let index = palette.len();
                                palette_lookup.insert(biome.clone(), index);
                                palette.push(biome.clone());
                                index
                            }
                        };
                        let index = (lz as usize * 4 + lx as usize) * sy + y as usize;
                        indices[index] = palette_index;
                    }
                }
            }
        }
        QuartBiomeChunk::from_palette(chunk, self.seed, min_y, height, palette, indices)
    }
    /// Generate the intermediate noise volume before surface rules or carvers.
    pub fn generate_noise(
        &self,
        evaluator: &mut DensityEvaluator,
        chunk: [i32; 2],
    ) -> Result<native_resources::noise_stage::NoiseStageChunk> {
        self.noise
            .generate(evaluator, chunk[0], chunk[1])?
            .expand_to_dimension(self.min_y(), self.height())
    }

    /// Generate an intermediate noise volume using this chunk's structure
    /// terrain context, restoring the evaluator context on success or failure.
    pub fn generate_noise_with_structure_context(
        &self,
        evaluator: &mut DensityEvaluator,
        chunk: [i32; 2],
        structure: Arc<Beardifier>,
    ) -> Result<native_resources::noise_stage::NoiseStageChunk> {
        ensure!(
            self.structure_context,
            "generator was compiled without structure context"
        );
        let previous = evaluator.replace_structure_terrain_context(Some(structure));
        let result = self.generate_noise(evaluator, chunk);
        evaluator.replace_structure_terrain_context(previous);
        result
    }

    /// The result is an intermediate SURFACE-stage chunk; it must not be saved
    /// or treated as a complete generated chunk.
    pub fn generate_surface(
        &self,
        provider: &mut impl ResourceProvider,
        evaluator: &mut DensityEvaluator,
        chunk: [i32; 2],
        neighborhood: &BiomeNeighborhood,
        classify: impl FnMut(&Value) -> Result<SurfaceBlockKind>,
    ) -> Result<SurfaceStageChunk> {
        neighborhood.validate(chunk, self.seed, self.min_y(), self.height())?;
        let blocks = self.generate_noise(evaluator, chunk)?;
        let preliminary = self
            .noise
            .preliminary_surface(evaluator, chunk[0], chunk[1])?;
        let x = chunk[0].checked_mul(16).context("block X overflow")?;
        let z = chunk[1].checked_mul(16).context("block Z overflow")?;
        let min = [x, self.noise.router().min_y, z];
        let size = [16, self.noise.router().height as u32, 16];
        let mut inputs = if self.structure_context {
            SeededSurfaceInputs::with_structure_context(
                provider,
                &self.surface,
                self.seed,
                self.noise.random_algorithm(),
                min,
                size,
                evaluator.structure_terrain_context().cloned(),
            )?
        } else {
            SeededSurfaceInputs::without_terrain_adjustments(
                provider,
                &self.surface,
                self.seed,
                self.noise.random_algorithm(),
                min,
                size,
            )?
        };
        let mut biome_zoom = BiomeZoomCache::new(neighborhood.zoom_seed);
        apply_surface(
            &blocks,
            &self.surface,
            &mut inputs,
            &preliminary,
            self.noise.sea_level(),
            classify,
            |x, y, z| {
                let quart = biome_zoom.quart_position(IVec3::new(x, y, z));
                neighborhood.biome_at_quart(quart)
            },
        )
    }

    /// Generate a surface with already generated structure pieces affecting this chunk.
    pub fn generate_surface_with_structure_context(
        &self,
        provider: &mut impl ResourceProvider,
        evaluator: &mut DensityEvaluator,
        chunk: [i32; 2],
        neighborhood: &BiomeNeighborhood,
        structure: Arc<Beardifier>,
        classify: impl FnMut(&Value) -> Result<SurfaceBlockKind>,
    ) -> Result<SurfaceStageChunk> {
        ensure!(
            self.structure_context,
            "generator was compiled without structure context"
        );
        let previous = evaluator.replace_structure_terrain_context(Some(structure));
        let result = self.generate_surface(provider, evaluator, chunk, neighborhood, classify);
        evaluator.replace_structure_terrain_context(previous);
        result
    }

    /// Generate the fresh-terrain carving mask. The caller must still apply it
    /// to the surface chunk with aquifer and block-replacement rules.
    pub fn generate_carving_mask(
        &mut self,
        provider: &mut impl ResourceProvider,
        evaluator: &mut DensityEvaluator,
        cache: &mut CarverCache,
        chunk: [i32; 2],
    ) -> Result<CarvingMask> {
        let min_y = self.noise.router().min_y;
        let height = self.noise.router().height;
        let previous = evaluator.replace_structure_terrain_context(None);
        let result = cache.generate(provider, self.seed, chunk, min_y, height, |source| {
            let x = source[0]
                .checked_mul(4)
                .context("carver biome quart X overflow")?;
            let z = source[1]
                .checked_mul(4)
                .context("carver biome quart Z overflow")?;
            Ok(self
                .source
                .sample_quart(self.noise.router(), evaluator, [x, 0, z])
                .clone())
        });
        evaluator.replace_structure_terrain_context(previous);
        result
    }

    /// Produce fresh terrain after surface rules and carvers. This is still an
    /// intermediate chunk: structures, features and lighting remain. Block
    /// classification must be stable for the active registry and pack stack.
    pub fn generate_carved_surface<P: ResourceProvider>(
        &mut self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut CarverCache,
        chunk: [i32; 2],
        neighborhood: &BiomeNeighborhood,
        tags: &native_resources::carver::tags::CarverBlockTags,
        mut classify: impl FnMut(&Value) -> Result<CarverBlockState>,
    ) -> Result<SurfaceStageChunk> {
        let mut result =
            self.generate_surface(provider, evaluator, chunk, neighborhood, |state| {
                let facts = classify(state)?;
                Ok(if facts.is_air {
                    SurfaceBlockKind::Air
                } else if facts.has_fluid {
                    SurfaceBlockKind::Fluid
                } else {
                    SurfaceBlockKind::Solid
                })
            })?;
        let mask = self.generate_carving_mask(provider, evaluator, cache, chunk)?;
        self.apply_carving_to_surface(
            provider,
            evaluator,
            &mut result,
            &mask,
            tags,
            &mut classify,
        )?;
        Ok(result)
    }

    /// Generate surface and carvers with one chunk-specific structure context.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_carved_surface_with_structure_context<P: ResourceProvider>(
        &mut self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        cache: &mut CarverCache,
        chunk: [i32; 2],
        neighborhood: &BiomeNeighborhood,
        tags: &native_resources::carver::tags::CarverBlockTags,
        structure: Arc<Beardifier>,
        classify: impl FnMut(&Value) -> Result<CarverBlockState>,
    ) -> Result<SurfaceStageChunk> {
        ensure!(
            self.structure_context,
            "generator was compiled without structure context"
        );
        let previous = evaluator.replace_structure_terrain_context(Some(structure));
        let result = self.generate_carved_surface(
            provider,
            evaluator,
            cache,
            chunk,
            neighborhood,
            tags,
            classify,
        );
        evaluator.replace_structure_terrain_context(previous);
        result
    }

    /// Apply a mask to a fresh surface-stage chunk from this generator. On
    /// error the partially modified chunk must be discarded.
    pub fn apply_carving_to_surface<P: ResourceProvider>(
        &mut self,
        provider: &mut P,
        evaluator: &mut DensityEvaluator,
        chunk: &mut SurfaceStageChunk,
        mask: &CarvingMask,
        tags: &native_resources::carver::tags::CarverBlockTags,
        mut classify: impl FnMut(&Value) -> Result<CarverBlockState>,
    ) -> Result<()> {
        ensure!(
            chunk.min_y == self.min_y && chunk.height == self.height,
            "surface chunk height does not match generator"
        );
        ensure!(
            chunk.carver_postprocessing.is_none(),
            "carving was already applied"
        );
        if !mask.is_empty() {
            let structure = evaluator.structure_terrain_context().cloned();
            let aquifer = self
                .noise
                .carving_aquifer(evaluator, chunk.chunk_position)?;
            let mut inputs = carving::FreshCarvingInputs::new(
                provider,
                tags,
                aquifer,
                &self.noise,
                &self.surface,
                &mut self.source,
                self.seed,
                self.structure_context,
                structure,
                &mut classify,
            );
            native_resources::carver::apply::apply_mask(chunk, mask, &mut inputs)?;
        } else {
            chunk.carver_postprocessing = chunk.surface_postprocessing.clone();
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "windows"))]
#[path = "worldgen/queued_saved_light_test.rs"]
mod queued_saved_light_test;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queued_saved_chunk_arrival_accepts_only_the_observed_neighbor() {
        use native_world::{
            generation_light::QueuedSectionLightTracker,
            loaded::{BLOCK_COUNT, BlockState, Chunk, ChunkPos, LIGHT_BYTES, Section, World},
        };

        let center = ChunkPos { x: 0, z: 0 };
        let east = ChunkPos { x: 1, z: 0 };
        let north = ChunkPos { x: 0, z: -1 };
        let is_air = |state: &BlockState| match state.name.as_str() {
            "minecraft:air" => Some(true),
            "minecraft:stone" => Some(false),
            _ => None,
        };
        for has_sky in [false, true] {
            for order in [
                SavedLightLoadOrder::SeparateDrains,
                SavedLightLoadOrder::SameDrain,
            ] {
                let mut world = World::new("minecraft:overworld");
                let air = world.intern_state(BlockState {
                    name: "minecraft:air".into(),
                    properties: BTreeMap::new(),
                });
                let stone = world.intern_state(BlockState {
                    name: "minecraft:stone".into(),
                    properties: BTreeMap::new(),
                });
                let mut sections = BTreeMap::new();
                for y in 0..2 {
                    let mut blocks = Box::new([air; BLOCK_COUNT]);
                    if y == 0 {
                        blocks[256] = stone;
                    }
                    sections.insert(
                        y,
                        Arc::new(Section {
                            blocks: Some(blocks),
                            biomes: None,
                            block_light: (y == 0).then(|| Box::new([0x33; LIGHT_BYTES])),
                            sky_light: (has_sky && y == 0).then(|| Box::new([0xff; LIGHT_BYTES])),
                        }),
                    );
                }
                world.chunks.insert(
                    center,
                    Arc::new(Chunk {
                        position: center,
                        status: Some("minecraft:full".into()),
                        block_light_correct: true,
                        sections,
                    }),
                );
                let terrain = CarvedTerrainWorld::new(MaterializedTerrain {
                    world,
                    position: center,
                    seed: 42,
                    min_y: 0,
                    height: 32,
                    postprocessing: Arc::from([]),
                    noise_postprocessing: None,
                    surface_postprocessing: None,
                    carver_postprocessing: None,
                });
                let tracker = QueuedSectionLightTracker::fresh(true, has_sky, []).unwrap();
                let mut engine = QueuedGenerationLightEngine::new(
                    &terrain,
                    tracker,
                    [],
                    BTreeMap::new(),
                    has_sky,
                    is_air,
                )
                .unwrap();
                engine
                    .load_saved_chunk(&terrain, center, order, is_air)
                    .unwrap();
                assert!(engine.tracker().active_chunks().contains(&center));

                let mut arrived = terrain.clone();
                let world = Arc::make_mut(&mut arrived.world);
                let mut chunk = world.chunks[&center].as_ref().clone();
                chunk.position = east;
                world.chunks.insert(east, Arc::new(chunk));
                assert!(engine.validate_terrain(&arrived).is_err());

                let mut unobserved = arrived.clone();
                let world = Arc::make_mut(&mut unobserved.world);
                let mut chunk = world.chunks[&center].as_ref().clone();
                chunk.position = north;
                world.chunks.insert(north, Arc::new(chunk));
                let before = engine.tracker().snapshot().clone();
                assert!(
                    engine
                        .load_saved_chunk(&unobserved, east, order, is_air)
                        .is_err()
                );
                assert_eq!(
                    before.same_complete_column(engine.tracker().snapshot(), center),
                    Some(true)
                );
                assert!(!engine.registered.contains_key(&east));
                assert!(!engine.tracker().active_chunks().contains(&east));

                engine
                    .load_saved_chunk(&arrived, east, order, is_air)
                    .unwrap();
                assert!(engine.tracker().active_chunks().contains(&east));
                assert!(engine.registered.contains_key(&east));
                assert_eq!(engine.sky_sources.contains_key(&east), has_sky);
                engine.validate_terrain(&arrived).unwrap();
                assert!(
                    engine
                        .load_saved_chunk(&arrived, east, order, is_air)
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn queued_schedule_lights_generated_chunk_next_to_saved_chunks() {
        use native_world::{
            block_light::LightBounds,
            generation_light::{LightChannel, QueuedLightEvent, QueuedSectionLightTracker},
            loaded::{BLOCK_COUNT, BlockState, Chunk, ChunkPos, LIGHT_BYTES, Section, World},
        };

        let center = ChunkPos { x: 0, z: 0 };
        let west = ChunkPos { x: -1, z: 0 };
        let bounds = LightBounds::new(0, 32).unwrap();
        let is_air = |state: &BlockState| match state.name.as_str() {
            "minecraft:air" => Some(true),
            "minecraft:stone" | "minecraft:torch" => Some(false),
            _ => None,
        };
        for has_sky in [true, false] {
            let mut world = World::new("minecraft:overworld");
            let state = |name: &str| BlockState {
                name: format!("minecraft:{name}"),
                properties: BTreeMap::new(),
            };
            let air = world.intern_state(state("air"));
            let stone = world.intern_state(state("stone"));
            let torch = world.intern_state(state("torch"));
            for x in -2..=2 {
                for z in -2..=2 {
                    let position = ChunkPos { x, z };
                    let mut sections = BTreeMap::new();
                    for y in 0..2 {
                        let mut blocks = Box::new([air; BLOCK_COUNT]);
                        if y == 0 {
                            blocks[256] = stone;
                        }
                        if position == center && y == 1 {
                            blocks[8 + 8 * 16 + 4 * 256] = torch;
                        }
                        sections.insert(
                            y,
                            Arc::new(Section {
                                blocks: Some(blocks),
                                biomes: None,
                                block_light: (position == west && y == 0)
                                    .then(|| Box::new([0x33; LIGHT_BYTES])),
                                sky_light: (has_sky && position == west && y == 0)
                                    .then(|| Box::new([0xff; LIGHT_BYTES])),
                            }),
                        );
                    }
                    world.chunks.insert(
                        position,
                        Arc::new(Chunk {
                            position,
                            status: Some(
                                if position == center {
                                    "minecraft:terrain"
                                } else {
                                    "minecraft:full"
                                }
                                .into(),
                            ),
                            block_light_correct: position != center,
                            sections,
                        }),
                    );
                }
            }
            let mut terrain = CarvedTerrainWorld::new(MaterializedTerrain {
                world,
                position: center,
                seed: 42,
                min_y: 0,
                height: 32,
                postprocessing: Arc::from([]),
                noise_postprocessing: None,
                surface_postprocessing: None,
                carver_postprocessing: None,
            });
            terrain.completed_decoration.insert(center);
            let registered: BTreeSet<_> = (-1..=1)
                .flat_map(|x| (-1..=1).map(move |z| ChunkPos { x, z }))
                .filter(|&position| position != center)
                .collect();
            let mut tracker = QueuedSectionLightTracker::fresh(true, has_sky, []).unwrap();
            let mut sources = BTreeMap::new();
            for &position in &registered {
                tracker.cover_chunk_halo(position).unwrap();
                let saved = QueuedSectionLightTracker::saved_chunk_events(
                    &terrain.world,
                    position,
                    bounds,
                    has_sky,
                )
                .unwrap();
                tracker.apply_events(&saved).unwrap();
                let statuses = QueuedSectionLightTracker::initialization_events(
                    &terrain.world,
                    position,
                    bounds,
                    is_air,
                )
                .unwrap();
                tracker.apply_events(&statuses).unwrap();
                let heights = if has_sky {
                    let heights: Arc<[i32; 256]> = Arc::from(
                        native_world::sky_light::generated_chunk_sky_sources(
                            &terrain.world,
                            bounds,
                            position,
                        )
                        .unwrap(),
                    );
                    let highest = *heights.iter().max().unwrap();
                    sources.insert(position, heights);
                    Some(highest)
                } else {
                    None
                };
                tracker
                    .apply_events(&[
                        QueuedLightEvent::Enable {
                            position,
                            enabled: true,
                            highest_source_y: heights,
                        },
                        QueuedLightEvent::Retain {
                            position,
                            retain: false,
                        },
                    ])
                    .unwrap();
            }
            // A previous load may have retained this column without leaving
            // queued layers. Java clears that flag after initialization.
            tracker
                .apply_events(&[QueuedLightEvent::Retain {
                    position: center,
                    retain: true,
                }])
                .unwrap();
            assert_eq!(
                tracker
                    .data_layer(LightChannel::Block, west, 0)
                    .unwrap()
                    .unwrap()
                    .bytes()[0],
                0x33
            );
            let incomplete = registered
                .iter()
                .copied()
                .filter(|&position| position != west);
            assert!(
                QueuedGenerationLightEngine::new(
                    &terrain,
                    tracker.clone(),
                    incomplete,
                    sources.clone(),
                    has_sky,
                    is_air
                )
                .is_err()
            );
            if has_sky {
                let mut missing_sources = sources.clone();
                missing_sources.remove(&west);
                assert!(
                    QueuedGenerationLightEngine::new(
                        &terrain,
                        tracker.clone(),
                        registered.iter().copied(),
                        missing_sources,
                        has_sky,
                        is_air,
                    )
                    .is_err()
                );
                let mut invalid_sources = sources.clone();
                Arc::make_mut(invalid_sources.get_mut(&west).unwrap())[0] = i32::MAX;
                assert!(
                    QueuedGenerationLightEngine::new(
                        &terrain,
                        tracker.clone(),
                        registered.iter().copied(),
                        invalid_sources,
                        has_sky,
                        is_air,
                    )
                    .is_err()
                );
            }
            let mut engine = QueuedGenerationLightEngine::new(
                &terrain,
                tracker,
                registered.iter().copied(),
                sources,
                has_sky,
                is_air,
            )
            .unwrap();
            let mut schedule = schedule::GenerationSchedule::new();
            schedule
                .request(center, schedule::GenerationStage::Light)
                .unwrap();
            let imported: Vec<_> = schedule
                .requirements()
                .map(|(pos, required)| {
                    (
                        pos,
                        if pos == center {
                            schedule::GenerationStage::Features
                        } else {
                            required
                        },
                    )
                })
                .collect();
            schedule.restore_imported(imported).unwrap();

            let mut stale = terrain.clone();
            Arc::make_mut(&mut stale.world)
                .set_block_id(-16, 1, 0, air)
                .unwrap();
            assert!(
                schedule
                    .run_queued_light_initialization(&stale, center, &mut engine, is_air)
                    .is_err()
            );
            assert_eq!(
                schedule.completed(center),
                Some(schedule::GenerationStage::Features)
            );
            schedule
                .run_queued_light_initialization(&terrain, center, &mut engine, is_air)
                .unwrap();
            let mut after_removal = engine.tracker().clone();
            after_removal
                .apply_events(&[QueuedLightEvent::SectionStatus {
                    position: center,
                    section_y: 1,
                    nonempty: false,
                }])
                .unwrap();
            for channel in [LightChannel::Block, LightChannel::Sky] {
                if channel == LightChannel::Sky && !has_sky {
                    continue;
                }
                assert!(
                    after_removal
                        .data_layer(channel, center, 2)
                        .unwrap()
                        .is_none(),
                    "initialization retained a removed {channel:?} layer"
                );
            }
            let visible = schedule
                .run_queued_light(&terrain, center, &mut engine)
                .unwrap();
            assert_eq!(visible.block_light([8, 20, 8]), Some(14));
            assert_eq!(
                schedule.completed(center),
                Some(schedule::GenerationStage::Light)
            );
            assert!(engine.tracker().active_chunks().contains(&center));
            assert_eq!(
                engine
                    .tracker()
                    .data_layer(LightChannel::Block, west, 0)
                    .unwrap()
                    .unwrap()
                    .bytes()[0],
                0x33
            );
            let before_unload = engine.tracker().snapshot().clone();
            assert!(engine.unload_chunk(&stale, west).is_err());
            assert_eq!(
                before_unload.same_complete_column(engine.tracker().snapshot(), west),
                Some(true)
            );
            assert!(engine.tracker().active_chunks().contains(&west));
            engine.unload_chunk(&terrain, west).unwrap();
            assert!(!engine.tracker().active_chunks().contains(&west));
            assert!(engine.tracker().active_chunks().contains(&center));
            assert!(!engine.registered.contains_key(&west));
            assert!(!engine.sky_sources.contains_key(&west));
            assert!(
                !engine
                    .tracker()
                    .data_sections()
                    .iter()
                    .any(|(pos, _)| *pos == west)
            );
            assert!(engine.unload_chunk(&terrain, west).is_err());
            for order in [
                SavedLightLoadOrder::SeparateDrains,
                SavedLightLoadOrder::SameDrain,
            ] {
                let mut reloaded = engine.clone();
                let before_failure = reloaded.tracker().snapshot().clone();
                assert!(
                    reloaded
                        .load_saved_chunk(&stale, west, order, is_air)
                        .is_err()
                );
                assert_eq!(
                    before_failure.same_complete_column(reloaded.tracker().snapshot(), west),
                    Some(true)
                );
                assert!(!reloaded.registered.contains_key(&west));
                reloaded
                    .load_saved_chunk(&terrain, west, order, is_air)
                    .unwrap();
                assert!(reloaded.tracker().active_chunks().contains(&west));
                assert!(reloaded.registered.contains_key(&west));
                assert_eq!(reloaded.sky_sources.contains_key(&west), has_sky);
                assert_eq!(
                    reloaded
                        .tracker()
                        .data_layer(LightChannel::Block, west, 0)
                        .unwrap()
                        .unwrap()
                        .bytes()[0],
                    0x33
                );
                let before_duplicate = reloaded.tracker().snapshot().clone();
                assert!(
                    reloaded
                        .load_saved_chunk(&terrain, west, order, is_air)
                        .is_err()
                );
                assert_eq!(
                    before_duplicate.same_complete_column(reloaded.tracker().snapshot(), west),
                    Some(true)
                );
            }
            let changed_neighbor = engine.validate_terrain(&stale).unwrap_err();
            assert!(format!("{changed_neighbor:#}").contains("active light neighborhood changed"));
            let mut changed_light = terrain.clone();
            let world = Arc::make_mut(&mut changed_light.world);
            let chunk = Arc::make_mut(world.chunks.get_mut(&west).unwrap());
            let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
            section.block_light.as_mut().unwrap()[0] = 0x44;
            let error = engine.validate_terrain(&changed_light).unwrap_err();
            assert!(format!("{error:#}").contains("active light neighborhood changed"));
            let mut equivalent_neighbor = terrain.clone();
            let world = Arc::make_mut(&mut equivalent_neighbor.world);
            let dirt = world.intern_state(state("dirt"));
            world.set_block_id(-16, 1, 0, dirt).unwrap();
            engine.validate_terrain(&equivalent_neighbor).unwrap();
            let mut distant = terrain.clone();
            let world = Arc::make_mut(&mut distant.world);
            let far = ChunkPos { x: 3, z: 3 };
            let mut added = world.chunks[&center].as_ref().clone();
            added.position = far;
            world.chunks.insert(far, Arc::new(added));
            engine.validate_terrain(&distant).unwrap();
            engine.validate_terrain(&terrain).unwrap();
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn light_section_air_count_accepts_registered_unsupported_states() {
        let game = native_resources::default_minecraft_dir().unwrap();
        let mut resources = native_resources::packs::ResourceStack::open(&game).unwrap();
        let registry = resources.vanilla_generated_block_registry().unwrap();
        let unsupported = registry
            .registered_ids()
            .find(|id| !registry.contains(id))
            .expect("expected unsupported schema");
        let state = native_world::loaded::BlockState {
            name: unsupported.into(),
            properties: BTreeMap::new(),
        };
        assert_eq!(
            generated_state_is_air(&registry, &state),
            Some(false),
            "{unsupported}"
        );
        let air = native_world::loaded::BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        };
        assert_eq!(generated_state_is_air(&registry, &air), Some(true));
        let mut malformed_air = air.clone();
        malformed_air
            .properties
            .insert("unknown".into(), "true".into());
        assert_eq!(generated_state_is_air(&registry, &malformed_air), None);
        let unknown = native_world::loaded::BlockState {
            name: "example:unknown".into(),
            properties: BTreeMap::new(),
        };
        assert_eq!(generated_state_is_air(&registry, &unknown), None);
    }

    #[test]
    fn generated_chunks_share_a_world_without_losing_flags_or_snapshots() {
        use native_world::loaded::{BlockState, ChunkPos};

        let make = |position: [i32; 2], seed, min_y, dimension: &str, reverse: bool| {
            let stone = Arc::new(json!("minecraft:stone"));
            let water = Arc::new(json!("minecraft:water"));
            let states = (0..4096)
                .map(|index| {
                    Arc::clone(if (index % 2 == 0) ^ reverse {
                        &stone
                    } else {
                        &water
                    })
                })
                .collect();
            let updates = (0..4096).map(|index| index % 17 == 0).collect();
            let mut noise = native_core::postprocessing::PostProcessing::new(min_y, 16).unwrap();
            noise.mark(position[0] * 16, min_y, position[1] * 16);
            noise.mark(position[0] * 16, min_y, position[1] * 16);
            let mut surface = noise.clone();
            surface.mark(position[0] * 16 + 1, min_y, position[1] * 16);
            let terrain = SurfaceStageChunk {
                chunk_position: position,
                min_y,
                height: 16,
                states,
                fluid_updates: updates,
                noise_postprocessing: Some(noise),
                surface_postprocessing: Some(surface),
                carver_postprocessing: None,
            };
            let biomes = QuartBiomeChunk::from_values(
                position,
                seed,
                min_y,
                16,
                vec![
                    ResourceId::parse(if reverse {
                        "minecraft:desert"
                    } else {
                        "minecraft:plains"
                    })
                    .unwrap();
                    64
                ],
            )
            .unwrap();
            materialize_carved_terrain(terrain, &biomes, dimension, |value| {
                Ok(BlockState {
                    name: value.as_str().unwrap().to_owned(),
                    properties: BTreeMap::new(),
                })
            })
            .unwrap()
        };

        let first_pos = ChunkPos { x: -1, z: 0 };
        let second_pos = ChunkPos { x: 0, z: 0 };
        let mut assembled =
            CarvedTerrainWorld::new(make([-1, 0], 42, -16, "minecraft:overworld", false));
        let before = assembled.snapshot();
        let second = make([0, 0], 42, -16, "minecraft:overworld", true);
        let second_flags = second.fluid_postprocessing().to_vec();
        assembled.insert(&second).unwrap();
        let after = assembled.snapshot();
        assert_eq!(before.chunks.len(), 1);
        assert_eq!(after.chunks.len(), 2);
        assert!(Arc::ptr_eq(
            &before.chunks[&first_pos],
            &after.chunks[&first_pos]
        ));
        assert_eq!(before.block(0, -16, 0), None);
        assert_eq!(after.block(-16, -16, 0).unwrap().name, "minecraft:stone");
        assert_eq!(after.block(0, -16, 0).unwrap().name, "minecraft:water");
        assert_eq!(after.biome(-1, -16, 0), Some("minecraft:plains"));
        assert_eq!(after.biome(0, -16, 0), Some("minecraft:desert"));
        assert_eq!(
            assembled
                .surface_postprocessing(first_pos)
                .unwrap()
                .sections()[0],
            [0, 0, 1]
        );
        assert_eq!(
            assembled
                .surface_postprocessing(second_pos)
                .unwrap()
                .sections()[0],
            [0, 0, 1]
        );
        assert_eq!(
            assembled
                .noise_postprocessing(first_pos)
                .unwrap()
                .sections()[0],
            [0, 0]
        );
        assert_eq!(
            assembled
                .noise_postprocessing(second_pos)
                .unwrap()
                .sections()[0],
            [0, 0]
        );
        assert_eq!(
            assembled.fluid_postprocessing(second_pos),
            Some(second_flags.as_slice())
        );
        assert_eq!(
            assembled.fluid_postprocessing(ChunkPos { x: 1, z: 0 }),
            None
        );

        for invalid in [
            make([0, 0], 42, -16, "minecraft:overworld", false),
            make([1, 0], 43, -16, "minecraft:overworld", false),
            make([1, 0], 42, 0, "minecraft:overworld", false),
            make([1, 0], 42, -16, "minecraft:the_nether", false),
        ] {
            assert!(assembled.insert(&invalid).is_err());
            assert!(Arc::ptr_eq(&after, &assembled.snapshot()));
            assert_eq!(
                assembled.fluid_postprocessing(second_pos),
                Some(second_flags.as_slice())
            );
        }

        use native_persistence::{
            heightmap::{
                GeneratedHeightmaps, HeightBounds, SavedGenerationHeightmaps,
                encode_generated_heightmaps,
            },
            nbt::{NamedTag, Tag},
        };
        use native_resources::mob_spawn_placement::MobSpawnHeightmap;
        let bounds = HeightBounds {
            min_y: -16,
            max_y: 0,
        };
        let mut surface = [-12; 256];
        surface[33] = -3;
        let ocean_wg = [-7; 256];
        let encoded = encode_generated_heightmaps(
            bounds,
            &GeneratedHeightmaps {
                world_surface: Some(&surface),
                ocean_floor: None,
                motion_blocking: None,
                motion_blocking_no_leaves: None,
                world_surface_wg: None,
                ocean_floor_wg: Some(&ocean_wg),
            },
        )
        .unwrap();
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![("Heightmaps".into(), encoded.clone())]),
        };
        let saved = SavedGenerationHeightmaps::read(&document, bounds).unwrap();
        let wrong_bounds = SavedGenerationHeightmaps::read(
            &document,
            HeightBounds {
                min_y: -32,
                max_y: 0,
            },
        )
        .unwrap();
        assert!(
            assembled
                .restore_saved_heightmaps(first_pos, &wrong_bounds)
                .is_err()
        );
        assert!(
            assembled
                .restore_saved_heightmaps(ChunkPos { x: 3, z: 0 }, &saved)
                .is_err()
        );
        assembled
            .restore_saved_heightmaps(first_pos, &saved)
            .unwrap();
        assert_eq!(
            assembled.generated_heightmap_data(first_pos).unwrap(),
            encoded
        );
        assert_eq!(
            assembled
                .primed_mob_spawn_height(-15, 2, MobSpawnHeightmap::WorldSurface)
                .unwrap(),
            Some(-3)
        );
        assert_eq!(
            assembled
                .primed_mob_spawn_height(-15, 2, MobSpawnHeightmap::OceanFloor)
                .unwrap(),
            None
        );
        assert!(
            assembled
                .restore_saved_heightmaps(first_pos, &saved)
                .is_err()
        );
        assert_eq!(
            assembled.generated_heightmap_data(first_pos).unwrap(),
            encoded
        );
        let third_pos = ChunkPos { x: 1, z: 0 };
        let saved_chunk = make([1, 0], 42, -16, "minecraft:overworld", false);
        let mut marks = native_core::postprocessing::PostProcessing::new(-16, 16).unwrap();
        marks.mark(17, -15, 1);
        marks.mark(17, -15, 1);
        let before_failed_import = assembled.snapshot();
        assert!(
            assembled
                .insert_saved_chunk(saved_chunk.world(), third_pos, &wrong_bounds, Some(&marks))
                .is_err()
        );
        assert!(Arc::ptr_eq(&before_failed_import, &assembled.snapshot()));
        let wrong_marks = native_core::postprocessing::PostProcessing::new(0, 16).unwrap();
        assert!(
            assembled
                .insert_saved_chunk(saved_chunk.world(), third_pos, &saved, Some(&wrong_marks))
                .is_err()
        );
        assert!(Arc::ptr_eq(&before_failed_import, &assembled.snapshot()));
        assembled
            .insert_saved_chunk(saved_chunk.world(), third_pos, &saved, Some(&marks))
            .unwrap();
        assert_eq!(
            assembled.generated_heightmap_data(third_pos).unwrap(),
            encoded
        );
        assert_eq!(
            assembled.postprocessing_marks_to_date(third_pos),
            Some(marks)
        );
        assert!(assembled.fluid_postprocessing(third_pos).is_none());
        assert_eq!(
            assembled.snapshot().block(16, -16, 0),
            saved_chunk.world().block(16, -16, 0)
        );
        assert!(
            assembled
                .insert_saved_chunk(saved_chunk.world(), third_pos, &saved, None)
                .is_err()
        );
    }

    #[test]
    fn materialized_terrain_preserves_states_biomes_and_postprocessing() {
        let position = [-2, 3];
        let height = 32usize;
        let stone = Arc::new(json!("minecraft:stone"));
        let water = Arc::new(json!({"id":"minecraft:water", "properties":{"level":"3"}}));
        let mut states = Vec::new();
        let mut updates = Vec::new();
        for z in 0..16usize {
            for x in 0..16usize {
                for y in 0..height {
                    states.push(Arc::clone(if (x + z + y) % 3 == 0 {
                        &water
                    } else {
                        &stone
                    }));
                    updates.push((x + y * 3 + z * 7) % 13 == 0);
                }
            }
        }
        let mut biome_values: Vec<_> = (0..16 * height / 4)
            .map(|i| {
                ResourceId::parse(if i % 2 == 0 {
                    "minecraft:plains"
                } else {
                    "minecraft:desert"
                })
                .unwrap()
            })
            .collect();
        // The palette is discovered in Z/X/Y order, but sections intern in
        // Y/Z/X order. The world registry must keep the latter order.
        biome_values[8] = ResourceId::parse("minecraft:forest").unwrap();
        let biomes =
            QuartBiomeChunk::from_values(position, 123, -16, height as i32, biome_values.clone())
                .unwrap();
        let terrain = SurfaceStageChunk {
            chunk_position: position,
            min_y: -16,
            height: height as i32,
            states,
            fluid_updates: updates.clone(),
            noise_postprocessing: None,
            surface_postprocessing: None,
            carver_postprocessing: None,
        };
        let mut resolved = 0;
        let generated =
            materialize_carved_terrain(terrain, &biomes, "minecraft:overworld", |value| {
                resolved += 1;
                if value.is_string() {
                    Ok(native_world::loaded::BlockState {
                        name: "minecraft:stone".into(),
                        properties: BTreeMap::new(),
                    })
                } else {
                    Ok(native_world::loaded::BlockState {
                        name: "minecraft:water".into(),
                        properties: BTreeMap::from([("level".into(), "3".into())]),
                    })
                }
            })
            .unwrap();
        assert_eq!(resolved, 2, "resolve each shared state once");
        assert_eq!(generated.fluid_postprocessing(), updates);
        assert_eq!((generated.min_y(), generated.height()), (-16, 32));
        assert_eq!(generated.fluid_postprocessing_at(0, -16, 0), Some(true));
        assert_eq!(
            generated.fluid_postprocessing_at(15, 15, 15),
            Some(updates[(15 * 16 + 15) * height + 31])
        );
        assert_eq!(generated.fluid_postprocessing_at(16, 0, 0), None);
        assert_eq!(generated.fluid_postprocessing_at(0, -17, 0), None);
        assert_eq!(generated.fluid_postprocessing_at(0, 16, 0), None);
        let world = generated.world();
        assert_eq!(
            world.biomes().collect::<Vec<_>>(),
            ["minecraft:plains", "minecraft:forest", "minecraft:desert"]
        );
        assert_eq!(world.biome_zoom_seed(), Some(obfuscate_seed(123)));
        let chunk = &world.chunks[&native_world::loaded::ChunkPos { x: -2, z: 3 }];
        assert_eq!(chunk.status.as_deref(), Some("minecraft:terrain"));
        assert!(!chunk.block_light_correct);
        for section in chunk.sections.values() {
            assert!(section.block_light.is_none() && section.sky_light.is_none());
        }
        for z in 0..16usize {
            for x in 0..16usize {
                for y in 0..height {
                    let block = world
                        .block(
                            position[0] * 16 + x as i32,
                            -16 + y as i32,
                            position[1] * 16 + z as i32,
                        )
                        .unwrap();
                    assert_eq!(
                        block.name,
                        if (x + z + y) % 3 == 0 {
                            "minecraft:water"
                        } else {
                            "minecraft:stone"
                        }
                    );
                    if block.name == "minecraft:water" {
                        assert_eq!(block.properties.get("level").map(String::as_str), Some("3"));
                    }
                    let biome = &biome_values[((z / 4) * 4 + x / 4) * (height / 4) + y / 4];
                    assert_eq!(
                        world.biome(
                            position[0] * 16 + x as i32,
                            -16 + y as i32,
                            position[1] * 16 + z as i32
                        ),
                        Some(format!("{}:{}", biome.namespace, biome.path).as_str())
                    );
                }
            }
        }
        let (world, flags, noise, surface, carver) = generated.into_parts();
        assert_eq!(flags.as_ref(), updates);
        assert!(noise.is_none());
        assert!(surface.is_none());
        assert!(carver.is_none());
        assert_eq!(world.chunks.len(), 1);
    }

    #[test]
    fn materialized_terrain_rejects_bad_ranges_and_unresolved_states() {
        let biomes = QuartBiomeChunk::from_values(
            [0, 0],
            0,
            0,
            16,
            vec![ResourceId::parse("minecraft:plains").unwrap(); 64],
        )
        .unwrap();
        let terrain = || SurfaceStageChunk {
            chunk_position: [0, 0],
            min_y: 0,
            height: 16,
            states: vec![Arc::new(json!("minecraft:stone")); 4096],
            fluid_updates: vec![false; 4096],
            noise_postprocessing: None,
            surface_postprocessing: None,
            carver_postprocessing: None,
        };
        assert!(
            materialize_carved_terrain(
                terrain(),
                &biomes,
                "minecraft:overworld",
                |_| anyhow::bail!("unregistered block")
            )
            .is_err()
        );
        let mut bad = terrain();
        bad.fluid_updates.pop();
        assert!(
            materialize_carved_terrain(bad, &biomes, "minecraft:overworld", |_| unreachable!())
                .is_err()
        );
        let mut bad = terrain();
        bad.chunk_position = [1, 0];
        assert!(
            materialize_carved_terrain(bad, &biomes, "minecraft:overworld", |_| unreachable!())
                .is_err()
        );
        let bad_biomes = QuartBiomeChunk::from_values(
            [i32::MAX, 0],
            0,
            0,
            16,
            vec![ResourceId::parse("minecraft:plains").unwrap(); 64],
        )
        .unwrap();
        let mut bad = terrain();
        bad.chunk_position = [i32::MAX, 0];
        assert!(
            materialize_carved_terrain(bad, &bad_biomes, "minecraft:overworld", |_| unreachable!())
                .is_err()
        );
        let high = QuartBiomeChunk::from_values(
            [0, 0],
            0,
            2048,
            16,
            vec![ResourceId::parse("minecraft:plains").unwrap(); 64],
        )
        .unwrap();
        let mut bad = terrain();
        bad.min_y = 2048;
        assert!(
            materialize_carved_terrain(bad, &high, "minecraft:overworld", |_| unreachable!())
                .is_err()
        );
    }
    struct Data;
    fn test_generated_drops(
        position: glam::IVec3,
        enabled: bool,
    ) -> postprocessing_drops::GeneratedBlockDrops {
        struct Loot;
        impl ResourceProvider for Loot {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok((path == "data/minecraft/loot_table/blocks/ladder.json").then(|| {
                    br#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:ladder"}]}]}"#.to_vec()
                }))
            }
        }
        let mut drops = postprocessing_drops::GeneratedBlockDrops::new(
            Arc::new(native_resources::loot::BlockLootTables::load(&mut Loot).unwrap()),
            42,
            native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
            native_core::random::LegacyRandom::new(9182),
            native_core::random::XoroshiroRandom::new(77),
            enabled,
        );
        drops
            .drop_block(
                position,
                &native_world::loaded::BlockState {
                    name: "minecraft:ladder".into(),
                    properties: BTreeMap::new(),
                },
            )
            .unwrap();
        drops
    }
    impl ResourceProvider for Data {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(if path.starts_with("data/minecraft/worldgen/biome/") {
                Some(br#"{"has_precipitation":true,"temperature":0.8,"carvers":[]}"#.to_vec())
            } else if path == "data/minecraft/tags/block/uncarvable.json" {
                Some(br#"{"values":[]}"#.to_vec())
            } else if path.starts_with("data/minecraft/worldgen/noise/") {
                Some(br#"{"base_octave":-4,"octave_count":2}"#.to_vec())
            } else {
                None
            })
        }
        fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
            ensure!(folder == "worldgen/biome", "unexpected registry");
            [
                "plains",
                "the_end",
                "end_highlands",
                "end_midlands",
                "small_end_islands",
                "end_barrens",
            ]
            .into_iter()
            .map(ResourceId::parse)
            .collect()
        }
    }
    fn definition() -> Value {
        json!({"type":"noise","biome_source":{"type":"fixed","biome":"minecraft:plains"},"settings":{
            "noise":{"min_y":0,"height":16},"legacy_random_source":false,"sea_level":8,
            "default_block":"minecraft:stone","default_fluid":"minecraft:water",
            "material_rule":{"type":"block","result_state":"minecraft:dirt"},
            "noise_router":{"final_density":1,"temperature":0,"vegetation":0,"continents":0,
                "erosion":0,"depth":0,"ridges":0,"chunk_surface_level":8}
        }})
    }
    #[test]
    fn generator_spawn_origin_uses_settings_and_validates_missing_targets() {
        let mut data = Data;
        let mut config = definition();
        let generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &config, 42, 0, 16).unwrap();
        assert_eq!(generator.spawn_height(), 64);
        assert!(generator.spawn_origin(&mut data).is_err());
        config["settings"]["spawn_target"] = json!([]);
        let generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &config, 42, 0, 16).unwrap();
        assert_eq!(generator.spawn_origin(&mut data).unwrap(), [0, 0]);
        config["settings"]["spawn_target"] = json!([{"minecraft:missing": [0, 1]}]);
        let generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &config, 42, 0, 16).unwrap();
        assert!(generator.spawn_origin(&mut data).is_err());
    }
    #[test]
    fn generator_uses_noise_settings_for_region_random() {
        use native_resources::{density::WorldgenRandom, worldgen_region_random::RegionRandom};
        use native_world::loaded::ChunkPos;

        for (legacy, algorithm) in [
            (true, WorldgenRandom::Legacy),
            (false, WorldgenRandom::Xoroshiro),
        ] {
            let mut config = definition();
            config["settings"]["legacy_random_source"] = json!(legacy);
            let generator =
                TerrainGenerator::without_terrain_adjustments(&mut Data, &config, 42, 0, 16)
                    .unwrap();
            let mut actual = generator.region_random(ChunkPos { x: -13, z: 17 });
            let mut expected = RegionRandom::new(42, algorithm, -13, 17);
            assert_eq!(actual.next_long(), expected.next_long());
        }
    }
    #[test]
    fn generator_reads_mob_generation_switch_and_rejects_invalid_values() {
        let mut data = Data;
        let mut config = definition();
        let generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &config, 42, 0, 16).unwrap();
        assert_eq!(generator.disable_mob_generation(), None);
        for disabled in [false, true] {
            config["settings"]["disable_mob_generation"] = json!(disabled);
            let generator =
                TerrainGenerator::without_terrain_adjustments(&mut data, &config, 42, 0, 16)
                    .unwrap();
            assert_eq!(generator.disable_mob_generation(), Some(disabled));
        }
        config["settings"]["disable_mob_generation"] = json!("false");
        assert!(
            TerrainGenerator::without_terrain_adjustments(&mut data, &config, 42, 0, 16).is_err()
        );
    }
    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_batch_tracks_light_registration_between_feature_steps() {
        use native_resources::{
            carver::tags::CarverBlockTags, dimension_lighting::GeneratedDimensionLighting,
        };
        use native_world::loaded::{BlockState, ChunkPos};
        struct FeatureData {
            crossing: Option<&'static str>,
            brown: bool,
        }
        impl ResourceProvider for FeatureData {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path == "data/minecraft/pig_variant/temperate.json" {
                    return Ok(Some(br#"{"spawn_conditions":[{"priority":0}]}"#.to_vec()));
                }
                if path == "data/minecraft/pig_sound_variant/classic.json" {
                    return Ok(Some(b"{}".to_vec()));
                }
                if path == "data/minecraft/worldgen/biome/plains.json" {
                    let mushroom = if self.brown {
                        "minecraft:brown_mushroom"
                    } else {
                        "minecraft:red_mushroom"
                    };
                    let mut features = vec![
                        json!({"feature":{"type":"minecraft:simple_block","to_place":{"id":mushroom},"schedule_tick":true},"placement":[{"type":"minecraft:offset","x":8,"y":8,"z":8}]}),
                    ];
                    if let Some(block) = self.crossing {
                        features.push(json!({"feature":{"type":"minecraft:simple_block","to_place":{"id":block}},"placement":[{"type":"minecraft:offset","x":-1,"y":8,"z":8}]}));
                    }
                    return Ok(Some(serde_json::to_vec(
                        &json!({"has_precipitation":true,"temperature":0.8,"carvers":[],"features":[features]}),
                    )?));
                }
                if path == "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                    || path == "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json"
                {
                    return Ok(Some(
                        br#"{"values":["minecraft:stone","minecraft:dirt","minecraft:melon"]}"#
                            .to_vec(),
                    ));
                }
                if path == "data/minecraft/tags/block/overrides_mushroom_light_requirement.json" {
                    return Ok(Some(br#"{"values":[]}"#.to_vec()));
                }
                if path
                    == "data/minecraft/tags/worldgen/biome/spawns_warm_variant_farm_animals.json"
                {
                    return Ok(Some(br#"{"values":["minecraft:plains"]}"#.to_vec()));
                }
                if matches!(
                    path,
                    "data/minecraft/tags/block/animals_spawnable_on.json"
                        | "data/minecraft/tags/block/goats_spawnable_on.json"
                        | "data/minecraft/tags/block/rabbits_spawnable_on.json"
                        | "data/minecraft/tags/block/sand.json"
                ) {
                    return Ok(Some(
                        br#"{"values":["minecraft:stone","minecraft:dirt"]}"#.to_vec(),
                    ));
                }
                Data.read_data(path)
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                if folder == "pig_variant" {
                    return Ok(vec![ResourceId::parse("minecraft:temperate")?]);
                }
                if folder == "pig_sound_variant" {
                    return Ok(vec![ResourceId::parse("minecraft:classic")?]);
                }
                Data.list_data(folder)
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game).unwrap();
        for crossing in [
            None,
            Some("minecraft:melon"),
            Some("minecraft:brown_mushroom"),
        ] {
            let changes_light = crossing == Some("minecraft:brown_mushroom");
            let generated_registry = resources.vanilla_generated_block_registry().unwrap();
            let mut block_registry: BTreeSet<String> =
                generated_registry.ids().map(str::to_owned).collect();
            block_registry.extend(
                [
                    "air",
                    "cave_air",
                    "void_air",
                    "bedrock",
                    "stone",
                    "dirt",
                    "water",
                    "lava",
                    "red_mushroom",
                    "melon",
                ]
                .into_iter()
                .map(|name| format!("minecraft:{name}")),
            );
            let mut data = FeatureData {
                crossing,
                brown: false,
            };
            let tags = CarverBlockTags::load(&mut data, &block_registry).unwrap();
            let generator =
                TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)
                    .unwrap();
            let mut batch =
                FreshTerrainBatch::new_without_structures(generator, tags, "minecraft:overworld")
                    .unwrap();
            let lighting = GeneratedDimensionLighting {
                dimension: ResourceId::parse("minecraft:overworld").unwrap(),
                dimension_type: None,
                inline_dimension_type: None,
                min_y: 0,
                height: 16,
                has_skylight: true,
                ambient_light: Some(0.0),
            };
            let center = ChunkPos { x: 0, z: 0 };
            let east = ChunkPos { x: 1, z: 0 };
            assert!(batch.request_light_initialization(center).is_err());
            batch
                .enable_decoration(&mut data, &BTreeSet::new(), block_registry, &lighting)
                .unwrap();
            batch
                .enable_light_initialization(generated_registry)
                .unwrap();
            assert!(batch.request_light_initialization_many([]).is_err());
            assert!(
                batch
                    .request_light_initialization_many([center, ChunkPos { x: i32::MAX, z: 0 }])
                    .is_err()
            );
            assert_eq!(batch.schedule().requested_chunks(), 0);
            batch
                .request_light_initialization_many([center, center])
                .unwrap();
            let mut classify = |v: &Value| -> Result<CarverBlockState> {
                let id = v
                    .as_str()
                    .or_else(|| v.get("id").and_then(Value::as_str))
                    .context("state ID")?;
                Ok(CarverBlockState {
                    is_air: id == "minecraft:air",
                    has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
                })
            };
            let mut resolve = |v: &Value| -> Result<BlockState> {
                Ok(BlockState {
                    name: v
                        .as_str()
                        .or_else(|| v.get("id").and_then(Value::as_str))
                        .context("state ID")?
                        .into(),
                    properties: BTreeMap::new(),
                })
            };
            while batch
                .step(&mut data, &mut classify, &mut resolve)
                .unwrap()
                .is_some()
            {}
            assert_eq!(
                batch.schedule().completed(center),
                Some(schedule::GenerationStage::InitializeLight)
            );
            let before = batch.snapshot().unwrap();
            assert_eq!(before.block(8, 8, 8).unwrap().name, "minecraft:dirt");
            assert!(batch.seal_for_light_propagation().is_err());
            batch.request_features(east).unwrap();
            let mut before_attempt = None;
            loop {
                if batch
                    .schedule()
                    .next_ready()
                    .is_some_and(|(_, stage)| stage == schedule::GenerationStage::Features)
                {
                    before_attempt = batch.snapshot();
                }
                match batch.step(&mut data, &mut classify, &mut resolve) {
                    Ok(Some(_)) => {}
                    Ok(None) if !changes_light => break,
                    Err(error) if changes_light => {
                        let message = format!("{error:#}");
                        assert!(
                            message.contains("registered light chunk has changed")
                                || message.contains("registered light behavior changed"),
                            "unexpected error: {message}"
                        );
                        break;
                    }
                    other => panic!("unexpected batch result {other:?}"),
                }
            }
            if changes_light {
                assert!(Arc::ptr_eq(
                    &before_attempt.unwrap(),
                    &batch.snapshot().unwrap()
                ));
                assert_eq!(
                    batch.schedule().completed(east),
                    Some(schedule::GenerationStage::Terrain)
                );
                assert!(!batch.is_complete());
                continue;
            }
            let after = batch.snapshot().unwrap();
            assert_eq!(
                after.block(24, 8, 8).unwrap().name,
                "minecraft:red_mushroom"
            );
            if crossing.is_some() {
                assert_eq!(after.block(15, 8, 8).unwrap().name, "minecraft:melon");
                assert!(!Arc::ptr_eq(
                    &before.chunks[&center],
                    &after.chunks[&center]
                ));
            } else {
                assert!(Arc::ptr_eq(&before.chunks[&center], &after.chunks[&center]));
            }
            let (schedule, _, terrain, light) = batch.into_parts().unwrap();
            assert_eq!(
                schedule.completed(east),
                Some(schedule::GenerationStage::Features)
            );
            let terrain = terrain.unwrap();
            let (FreshBatchLight::Initialized(tracker), registry) = light.unwrap() else {
                panic!("expected registered but unpropagated lighting");
            };
            assert_eq!(tracker.sky_sources(&terrain, center).unwrap()[0], 16);
            let visible = tracker
                .snapshot(&terrain, [east, ChunkPos { x: 3, z: 0 }], &registry)
                .unwrap();
            assert_eq!(visible.sky_light([24, 8, 8]), Some(0));
            assert_eq!(visible.sky_light([48, 8, 8]), Some(15));
        }
        // Prepare a frozen 3x3 registration batch, then propagate exactly one
        // chunk. Brown mushrooms emit level one in the no-sky dimension.
        let generated_registry = resources.vanilla_generated_block_registry().unwrap();
        let mut block_registry: BTreeSet<String> =
            generated_registry.ids().map(str::to_owned).collect();
        block_registry.extend(
            [
                "air",
                "cave_air",
                "void_air",
                "bedrock",
                "stone",
                "dirt",
                "water",
                "lava",
                "melon",
                "brown_mushroom",
            ]
            .into_iter()
            .map(|name| format!("minecraft:{name}")),
        );
        let mut data = FeatureData {
            crossing: None,
            brown: true,
        };
        let tags = CarverBlockTags::load(&mut data, &block_registry).unwrap();
        let mob_height_tags =
            native_resources::heightmap_tags::HeightmapTags::load(&mut data, &block_registry)
                .unwrap();
        let ground_spawn_tags =
            native_resources::worldgen_mob_rules::GroundSpawnTags::load(&mut data, &block_registry)
                .unwrap();
        let mut spawn_settings = definition();
        spawn_settings["settings"]["disable_mob_generation"] = json!(false);
        let generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &spawn_settings, 42, 0, 16)
                .unwrap();
        let mut batch =
            FreshTerrainBatch::new_without_structures(generator, tags, "minecraft:overworld")
                .unwrap();
        let lighting = GeneratedDimensionLighting {
            dimension: ResourceId::parse("minecraft:overworld").unwrap(),
            dimension_type: None,
            inline_dimension_type: None,
            min_y: 0,
            height: 16,
            has_skylight: false,
            ambient_light: Some(0.0),
        };
        batch
            .enable_decoration(&mut data, &BTreeSet::new(), block_registry, &lighting)
            .unwrap();
        batch
            .enable_light_initialization(generated_registry)
            .unwrap();
        let center = ChunkPos { x: 0, z: 0 };
        let east = ChunkPos { x: 1, z: 0 };
        let later = ChunkPos { x: 2, z: 0 };
        assert!(batch.mob_spawn_biome(center).is_err());
        for z in -1..=1 {
            for x in -1..=1 {
                batch
                    .request_light_initialization(ChunkPos { x, z })
                    .unwrap();
            }
        }
        batch.request_features(later).unwrap();
        assert!(batch.seal_for_light_propagation().is_err());
        let mut classify = |v: &Value| -> Result<CarverBlockState> {
            let id = v
                .as_str()
                .or_else(|| v.get("id").and_then(Value::as_str))
                .context("state ID")?;
            Ok(CarverBlockState {
                is_air: id == "minecraft:air",
                has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
            })
        };
        let mut resolve = |v: &Value| -> Result<BlockState> {
            Ok(BlockState {
                name: v
                    .as_str()
                    .or_else(|| v.get("id").and_then(Value::as_str))
                    .context("state ID")?
                    .into(),
                properties: BTreeMap::new(),
            })
        };
        while batch
            .step(&mut data, &mut classify, &mut resolve)
            .unwrap()
            .is_some()
        {}
        assert!(batch.request_light(center).is_err());
        batch.seal_for_light_propagation().unwrap();
        assert!(batch.request(east).is_err());
        assert!(batch.request_features(east).is_err());
        assert!(batch.request_light_initialization(east).is_err());
        assert!(batch.request_light(east).is_err()); // eastern 3x3 is not fully initialized
        assert!(batch.is_complete());
        let before = batch.light_snapshot([center]).unwrap();
        let original = batch.snapshot().unwrap();
        let tracked = batch.section_light_tracker([center]).unwrap();
        assert_eq!(
            before.same_complete_column(tracked.snapshot(), center),
            Some(true)
        );
        let nonempty = original.chunks[&center].sections[&0]
            .blocks
            .as_ref()
            .unwrap()
            .iter()
            .any(|id| {
                !matches!(
                    original.state(*id).unwrap().name.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                )
            });
        assert_eq!(tracked.is_data_section(center, 0), nonempty);
        let before_view = batch.lit_snapshot([center]).unwrap();
        assert!(batch.lit_render_snapshot([center]).is_err());
        assert!(batch.lit_render_snapshot([]).is_err());
        assert!(Arc::ptr_eq(
            &before_view,
            &batch.lit_snapshot([center]).unwrap()
        ));
        assert!(batch.lit_snapshot([ChunkPos { x: 100, z: 100 }]).is_err());
        assert!(Arc::ptr_eq(&original, &batch.lit_snapshot([]).unwrap()));
        assert!(Arc::ptr_eq(
            &original.chunks[&east],
            &before_view.chunks[&east]
        ));
        assert!(!Arc::ptr_eq(
            &original.chunks[&center],
            &before_view.chunks[&center]
        ));
        assert_eq!(original.light(8, 8, 8, false), None);
        assert_eq!(before_view.light(8, 8, 8, false), Some(0));
        assert_eq!(before.block_light([8, 8, 8]), Some(0));
        let expanded_view = batch.lit_snapshot([center, east]).unwrap();
        assert!(Arc::ptr_eq(
            &before_view.chunks[&center],
            &expanded_view.chunks[&center]
        ));
        assert!(!Arc::ptr_eq(
            &original.chunks[&east],
            &expanded_view.chunks[&east]
        ));
        let east_light = batch.light_snapshot([east]).unwrap();
        assert_eq!(
            expanded_view.light(24, 8, 8, false),
            east_light.block_light([24, 8, 8])
        );
        assert_eq!(
            expanded_view.light(24, 8, 8, true),
            east_light.sky_light([24, 8, 8])
        );
        let reduced_view = batch.lit_snapshot([east]).unwrap();
        assert!(Arc::ptr_eq(
            &original.chunks[&center],
            &reduced_view.chunks[&center]
        ));
        assert!(Arc::ptr_eq(
            &expanded_view.chunks[&east],
            &reduced_view.chunks[&east]
        ));
        assert_eq!(before_view.light(8, 8, 8, false), Some(0));
        batch.request_light(center).unwrap();
        assert_eq!(
            batch.step(&mut data, &mut classify, &mut resolve).unwrap(),
            Some((center, schedule::GenerationStage::Light))
        );
        let active = batch.light_snapshot([center]).unwrap();
        let tracked = batch.section_light_tracker([center]).unwrap();
        assert_eq!(
            active.same_complete_column(tracked.snapshot(), center),
            Some(true)
        );
        assert!(
            batch
                .step(&mut data, &mut classify, &mut resolve)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            batch.mob_spawn_biome(center).unwrap(),
            ResourceId::parse("minecraft:plains").unwrap()
        );
        {
            use native_resources::mob_spawn_placement::{
                MobSpawnHeightmap, TopMobSpawnPosition, on_ground_spawn_position_ok,
            };
            let border = crate::respawn::RespawnBorder {
                min_x: -100.0,
                max_x: 100.0,
                min_z: -100.0,
                max_z: 100.0,
            };
            let tag = BTreeSet::new();
            let mut view = GeneratedMobPlacementView::new(
                &batch,
                MobSpawnHeightmap::MotionBlockingNoLeaves,
                border,
                &tag,
                &mob_height_tags,
            )
            .unwrap();
            let mut search = TopMobSpawnPosition::new(8, 8, 0, false);
            let top = loop {
                if let Some(pos) = search.poll(&mut view, 1).unwrap() {
                    break pos;
                }
            };
            assert_eq!(top, IVec3::new(8, 16, 8));
            assert!(on_ground_spawn_position_ok(&mut view, top).unwrap());
            let tag = BTreeSet::from(["minecraft:void_air".into()]);
            let mut view = GeneratedMobPlacementView::new(
                &batch,
                MobSpawnHeightmap::MotionBlockingNoLeaves,
                border,
                &tag,
                &mob_height_tags,
            )
            .unwrap();
            assert!(!on_ground_spawn_position_ok(&mut view, top).unwrap());
            assert!(
                on_ground_spawn_position_ok(&mut view, IVec3::new(1000, 16, 8)).is_ok_and(|ok| !ok)
            );
        }
        // The snapshot has never had these maps requested; a query should
        // still work without materializing or modifying any terrain blocks.
        batch.forget_final_heightmaps_for_test(center);
        {
            use native_resources::mob_spawn_placement::{MobPlacementWorld, MobSpawnHeightmap};
            let before = batch.snapshot().unwrap();
            let border = crate::respawn::RespawnBorder {
                min_x: -100.0,
                max_x: 100.0,
                min_z: -100.0,
                max_z: 100.0,
            };
            let tag = BTreeSet::new();
            for kind in [
                MobSpawnHeightmap::WorldSurface,
                MobSpawnHeightmap::OceanFloor,
                MobSpawnHeightmap::MotionBlocking,
                MobSpawnHeightmap::MotionBlockingNoLeaves,
            ] {
                assert_eq!(batch.primed_mob_spawn_height(8, 8, kind).unwrap(), None);
                let mut view =
                    GeneratedMobPlacementView::new(&batch, kind, border, &tag, &mob_height_tags)
                        .unwrap();
                assert_eq!(view.height(8, 8).unwrap(), 16);
                assert_eq!(view.height(8, 8).unwrap(), 16);
            }
            let changed_position = IVec3::new(8, 15, 8);
            let mut postprocessed = Arc::clone(&before);
            let world = Arc::make_mut(&mut postprocessed);
            let original = world.block(8, 15, 8).unwrap();
            let replacement = if original.name == "minecraft:stone" {
                "minecraft:dirt"
            } else {
                "minecraft:stone"
            };
            let replacement = world.intern_state(BlockState {
                name: replacement.into(),
                properties: BTreeMap::new(),
            });
            assert!(world.set_block_id(8, 15, 8, replacement).unwrap());
            for kind in [
                MobSpawnHeightmap::WorldSurface,
                MobSpawnHeightmap::OceanFloor,
                MobSpawnHeightmap::MotionBlocking,
                MobSpawnHeightmap::MotionBlockingNoLeaves,
            ] {
                let mut view =
                    GeneratedMobPlacementView::new(&batch, kind, border, &tag, &mob_height_tags)
                        .unwrap();
                // Cache the source facts first: installing the guard must not
                // allow a subsequent block query to bypass validation.
                assert!(view.is_air(changed_position).is_ok());
                view.set_terrain_guard(GeneratedCreatureTerrainGuard::new(
                    Arc::clone(&postprocessed),
                    BTreeSet::from([center]),
                    BTreeMap::from([((8, 8), [16; 4])]),
                    0,
                ));
                assert_eq!(view.height(8, 8).unwrap(), 16);
                assert!(view.is_air(changed_position).is_err());
                view.set_terrain_guard(GeneratedCreatureTerrainGuard::new(
                    Arc::clone(&postprocessed),
                    BTreeSet::from([center]),
                    BTreeMap::from([((8, 8), [15; 4])]),
                    0,
                ));
                assert!(view.height(8, 8).is_err());
            }
            assert!(Arc::ptr_eq(&before, &batch.snapshot().unwrap()));
        }
        let mut mob_spawns = native_resources::mob_spawns::CreatureSpawns::default();
        let attributes = json!({"gameplay/natural_mob_spawns":{
            "spawns_by_category":{"creature":[{"type":"minecraft:sheep","count":2,"weight":1}]},
            "spawn_costs":{}
        }});
        mob_spawns.apply(
            native_resources::mob_spawns::CreatureSpawnLayer::from_attributes(&attributes, |_| {
                Some(false)
            })
            .unwrap()
            .unwrap(),
        );
        let mut planner = batch
            .plan_creature_spawning(center, true, 0.999_999_9, mob_spawns.clone())
            .unwrap();
        let native_resources::worldgen_mob_spawner::CreatureSpawnProgress::Attempt(attempt) =
            planner.next(1).unwrap()
        else {
            panic!("expected creature attempt")
        };
        assert!((0..16).contains(&attempt.x) && (0..16).contains(&attempt.z));
        {
            use native_resources::mob_spawn_placement::MobSpawnHeightmap;
            use native_resources::worldgen_mob_spawner::CreatureSpawnProgress;
            let border = crate::respawn::RespawnBorder {
                min_x: -100.0,
                max_x: 100.0,
                min_z: -100.0,
                max_z: 100.0,
            };
            let tag = BTreeSet::new();
            let mut view = GeneratedMobPlacementView::new(
                &batch,
                MobSpawnHeightmap::MotionBlockingNoLeaves,
                border,
                &tag,
                &mob_height_tags,
            )
            .unwrap();
            let mut probe = GeneratedCreatureProbe::new(attempt.clone(), 0, false, true);
            assert!(probe.collision_geometry(IVec3::ZERO).is_err());
            let top = loop {
                match probe.poll(&mut planner, &mut view, 1).unwrap() {
                    GeneratedCreatureProbeProgress::Pending => continue,
                    GeneratedCreatureProbeProgress::NeedsCollision(pos) => break pos,
                    GeneratedCreatureProbeProgress::Rejected => {
                        panic!("unexpected placement rejection")
                    }
                }
            };
            assert_eq!(top, IVec3::new(attempt.x, 16, attempt.z));
            let geometry = probe.collision_geometry(top).unwrap();
            assert!(geometry.position[0] >= f64::from(0.9_f32));
            assert!(geometry.position[2] >= f64::from(0.9_f32));
            assert_eq!(geometry.position[1], 16.0);
            assert!(probe.collision_geometry(top + IVec3::Y).is_err());
            assert_eq!(
                probe.check_collision(&mut planner, &view).unwrap(),
                GeneratedCreatureCollisionProgress::NeedsSpawnRules(geometry)
            );
            assert_eq!(
                planner.next(0).unwrap(),
                CreatureSpawnProgress::Attempt(attempt.clone())
            );
            let mut rule_planner = batch
                .plan_creature_spawning(center, true, 0.999_999_9, mob_spawns.clone())
                .unwrap();
            assert_eq!(
                rule_planner.next(1).unwrap(),
                CreatureSpawnProgress::Attempt(attempt.clone())
            );
            let mut rule_probe = GeneratedCreatureProbe::new(attempt.clone(), 0, false, true);
            assert!(
                rule_probe
                    .check_spawn_rules(&mut rule_planner, &mut view, &ground_spawn_tags)
                    .is_err()
            );
            loop {
                match rule_probe.poll(&mut rule_planner, &mut view, 1).unwrap() {
                    GeneratedCreatureProbeProgress::Pending => continue,
                    GeneratedCreatureProbeProgress::NeedsCollision(_) => break,
                    GeneratedCreatureProbeProgress::Rejected => {
                        panic!("unexpected rule probe placement rejection")
                    }
                }
            }
            assert_eq!(
                rule_probe
                    .check_collision(&mut rule_planner, &view)
                    .unwrap(),
                GeneratedCreatureCollisionProgress::NeedsSpawnRules(geometry)
            );
            let light_pos = [
                geometry.position[0].floor() as i32,
                geometry.position[1].floor() as i32,
                geometry.position[2].floor() as i32,
            ];
            assert!(
                batch
                    .light_snapshot([center])
                    .unwrap()
                    .raw_brightness(light_pos, 0)
                    .unwrap()
                    <= 8
            );
            assert_eq!(
                rule_probe
                    .check_spawn_rules(&mut rule_planner, &mut view, &ground_spawn_tags)
                    .unwrap(),
                GeneratedCreatureRuleProgress::Rejected
            );
            let CreatureSpawnProgress::Attempt(next) = rule_planner.next(0).unwrap() else {
                panic!("expected retry");
            };
            assert_eq!(
                (next.x, next.z, next.attempt),
                (attempt.x, attempt.z, attempt.attempt + 1)
            );
            // Exercise the successful boundary of the same generated-ground
            // path with a controlled visible light layer at brightness nine.
            let mut light = native_world::generation_light::VisibleLightSnapshot::new(true, false);
            light.insert_complete_column(
                center,
                native_world::generation_light::VisibleLightColumn::new(
                    BTreeMap::from([(1, Arc::new([0x99; native_world::loaded::LIGHT_BYTES]))]),
                    BTreeMap::new(),
                ),
            );
            view.set_rule_light_for_test(center, light);
            let mut accepted_planner = batch
                .plan_creature_spawning(center, true, 0.999_999_9, mob_spawns.clone())
                .unwrap();
            assert_eq!(
                accepted_planner.next(1).unwrap(),
                CreatureSpawnProgress::Attempt(attempt.clone())
            );
            let mut accepted = GeneratedCreatureProbe::new(attempt.clone(), 0, false, true);
            loop {
                match accepted.poll(&mut accepted_planner, &mut view, 1).unwrap() {
                    GeneratedCreatureProbeProgress::Pending => continue,
                    GeneratedCreatureProbeProgress::NeedsCollision(_) => break,
                    GeneratedCreatureProbeProgress::Rejected => {
                        panic!("unexpected accepted probe placement rejection")
                    }
                }
            }
            assert_eq!(
                accepted
                    .check_collision(&mut accepted_planner, &view)
                    .unwrap(),
                GeneratedCreatureCollisionProgress::NeedsSpawnRules(geometry)
            );
            assert_eq!(
                accepted
                    .check_spawn_rules(&mut accepted_planner, &mut view, &ground_spawn_tags)
                    .unwrap(),
                GeneratedCreatureRuleProgress::NeedsConstruction(geometry)
            );
            assert_eq!(
                accepted_planner.next(0).unwrap(),
                CreatureSpawnProgress::Attempt(attempt.clone())
            );
            assert!(
                accepted
                    .check_spawn_rules(&mut accepted_planner, &mut view, &ground_spawn_tags)
                    .is_err()
            );
            // The harness represents a successful external constructor. The
            // entity itself is not yet implemented by this generation path.
            let pose = accepted.mark_constructed(&mut accepted_planner).unwrap();
            assert_eq!(pose.geometry, geometry);
            assert!((0.0..360.0).contains(&pose.yaw));
            assert_eq!(accepted_planner.created_attempt(), Some(attempt.clone()));
            assert!(accepted_planner.next(0).is_err());
            assert_eq!(
                accepted
                    .check_instance_rules(&mut accepted_planner, &mut view)
                    .unwrap(),
                GeneratedCreatureInstanceRuleProgress::Rejected
            );
            let CreatureSpawnProgress::Attempt(next) = accepted_planner.next(0).unwrap() else {
                panic!("expected post-construction retry");
            };
            assert_eq!(
                (next.member, next.attempt),
                (attempt.member, attempt.attempt + 1)
            );
            assert!(accepted.mark_constructed(&mut accepted_planner).is_err());

            let mut light = native_world::generation_light::VisibleLightSnapshot::new(true, false);
            light.insert_complete_column(
                center,
                native_world::generation_light::VisibleLightColumn::new(
                    BTreeMap::from([(1, Arc::new([0xff; native_world::loaded::LIGHT_BYTES]))]),
                    BTreeMap::new(),
                ),
            );
            view.set_rule_light_for_test(center, light);
            let mut bright_planner = batch
                .plan_creature_spawning(center, true, 0.999_999_9, mob_spawns.clone())
                .unwrap();
            assert_eq!(
                bright_planner.next(1).unwrap(),
                CreatureSpawnProgress::Attempt(attempt.clone())
            );
            let mut bright = GeneratedCreatureProbe::new(attempt.clone(), 0, false, true);
            loop {
                match bright.poll(&mut bright_planner, &mut view, 1).unwrap() {
                    GeneratedCreatureProbeProgress::Pending => continue,
                    GeneratedCreatureProbeProgress::NeedsCollision(_) => break,
                    GeneratedCreatureProbeProgress::Rejected => {
                        panic!("unexpected bright probe rejection")
                    }
                }
            }
            assert_eq!(
                bright.check_collision(&mut bright_planner, &view).unwrap(),
                GeneratedCreatureCollisionProgress::NeedsSpawnRules(geometry)
            );
            assert_eq!(
                bright
                    .check_spawn_rules(&mut bright_planner, &mut view, &ground_spawn_tags)
                    .unwrap(),
                GeneratedCreatureRuleProgress::NeedsConstruction(geometry)
            );
            let bright_pose = bright.mark_constructed(&mut bright_planner).unwrap();
            assert_eq!(
                bright
                    .check_instance_rules(&mut bright_planner, &mut view)
                    .unwrap(),
                GeneratedCreatureInstanceRuleProgress::NeedsObstruction(bright_pose)
            );
            assert_eq!(bright_planner.created_attempt(), Some(attempt.clone()));
            assert!(
                bright
                    .check_instance_rules(&mut bright_planner, &mut view)
                    .is_err()
            );
            // Exercise a turtle from the candidate through its saved draft.
            // The fixture's active sand tag includes the stone surface.
            view.set_sea_level_for_test(16);
            let mut turtle_spawns = native_resources::mob_spawns::CreatureSpawns::default();
            turtle_spawns.apply(
                native_resources::mob_spawns::CreatureSpawnLayer::from_attributes(
                    &json!({"gameplay/natural_mob_spawns":{"spawns_by_category":{"creature":[{"type":"minecraft:turtle","count":2,"weight":1}]},"spawn_costs":{}}}),
                    |_| Some(false),
                )
                .unwrap()
                .unwrap(),
            );
            let mut turtle_planner = batch
                .plan_creature_spawning(center, true, 0.999_999_9, turtle_spawns)
                .unwrap();
            let CreatureSpawnProgress::Attempt(turtle_attempt) = turtle_planner.next(1).unwrap()
            else {
                panic!("expected turtle attempt")
            };
            let mut turtle = GeneratedCreatureProbe::new(turtle_attempt, 0, false, true);
            loop {
                match turtle.poll(&mut turtle_planner, &mut view, 1).unwrap() {
                    GeneratedCreatureProbeProgress::Pending => continue,
                    GeneratedCreatureProbeProgress::NeedsCollision(_) => break,
                    GeneratedCreatureProbeProgress::Rejected => panic!("turtle placement rejected"),
                }
            }
            let GeneratedCreatureCollisionProgress::NeedsSpawnRules(turtle_geometry) =
                turtle.check_collision(&mut turtle_planner, &view).unwrap()
            else {
                panic!("turtle collision rejected")
            };
            assert_eq!(
                turtle
                    .check_spawn_rules(&mut turtle_planner, &mut view, &ground_spawn_tags)
                    .unwrap(),
                GeneratedCreatureRuleProgress::NeedsConstruction(turtle_geometry)
            );
            let turtle_pose = turtle.mark_constructed(&mut turtle_planner).unwrap();
            assert_eq!(
                turtle
                    .check_instance_rules(&mut turtle_planner, &mut view)
                    .unwrap(),
                GeneratedCreatureInstanceRuleProgress::NeedsObstruction(turtle_pose)
            );
            let turtle_bounds = native_world::movement::BoundingBox {
                min: glam::DVec3::from_array(turtle_geometry.min),
                max: glam::DVec3::from_array(turtle_geometry.max),
            };
            assert_eq!(
                turtle
                    .check_obstruction(&mut turtle_planner, &mut view, turtle_bounds)
                    .unwrap(),
                GeneratedCreatureObstructionProgress::NeedsFinalization(turtle_pose)
            );
            let mut turtle_random = batch.spawn_region_random(center);
            let mut turtle_group =
                native_resources::worldgen_region_random::AnimalGroupData::default();
            let addition = turtle
                .prepare_fresh_turtle(
                    &mut turtle_planner,
                    &mut turtle_random,
                    &mut turtle_group,
                    [0, 1, 0, 2],
                )
                .unwrap();
            let GeneratedEntityRecord::Saved(tag) = addition.record else {
                panic!("expected saved turtle")
            };
            assert_eq!(
                tag.get("id"),
                Some(&native_persistence::nbt::Tag::String(
                    "minecraft:turtle".into()
                ))
            );
            assert_eq!(
                tag.get("home_pos"),
                Some(&native_persistence::nbt::Tag::IntArray(
                    addition.block_position.to_vec()
                ))
            );
            assert_eq!(turtle_group.size, 1);
            // The harness's constructed sheep has the verified unscaled box;
            // spawn_scale for this type is 1.0.
            let entity_bounds = native_world::movement::BoundingBox {
                min: glam::DVec3::from_array(geometry.min),
                max: glam::DVec3::from_array(geometry.max),
            };
            // Exercise the generated registry and repeated-state fluid cache
            // on a real in-bounds section before the out-of-height box scan.
            use super::mob_obstruction::FluidScanWorld;
            let ground = IVec3::new(
                geometry.position[0].floor() as i32,
                15,
                geometry.position[2].floor() as i32,
            );
            assert!(!view.has_fluid(ground).unwrap());
            assert!(!view.has_fluid(ground).unwrap());
            let missing_bounds = native_world::movement::BoundingBox {
                min: entity_bounds.min + glam::DVec3::new(1000.0, 0.0, 0.0),
                max: entity_bounds.max + glam::DVec3::new(1000.0, 0.0, 0.0),
            };
            assert!(
                bright
                    .check_obstruction(&mut bright_planner, &mut view, missing_bounds)
                    .is_err()
            );
            assert_eq!(bright_planner.created_attempt(), Some(attempt.clone()));
            assert_eq!(
                bright
                    .check_obstruction(&mut bright_planner, &mut view, entity_bounds)
                    .unwrap(),
                GeneratedCreatureObstructionProgress::NeedsFinalization(bright_pose)
            );
            assert!(
                bright
                    .check_obstruction(&mut bright_planner, &mut view, entity_bounds)
                    .is_err()
            );
            let tag = BTreeSet::from(["minecraft:void_air".into()]);
            let mut view = GeneratedMobPlacementView::new(
                &batch,
                MobSpawnHeightmap::MotionBlockingNoLeaves,
                border,
                &tag,
                &mob_height_tags,
            )
            .unwrap();
            let mut denied = GeneratedCreatureProbe::new(attempt.clone(), 0, false, true);
            loop {
                match denied.poll(&mut planner, &mut view, 1).unwrap() {
                    GeneratedCreatureProbeProgress::Pending => continue,
                    GeneratedCreatureProbeProgress::Rejected => break,
                    GeneratedCreatureProbeProgress::NeedsCollision(_) => {
                        panic!("tagged void air was accepted")
                    }
                }
            }
            assert!(denied.poll(&mut planner, &mut view, 1).is_err());
            drop(view);

            let position = geometry
                .position
                .map(|coordinate| coordinate.floor() as i32);
            let tags =
                native_resources::worldgen_region_random::SheepBiomeTags::load(&mut data).unwrap();
            let mut random = native_resources::worldgen_region_random::RegionRandom::new(
                42,
                native_resources::density::WorldgenRandom::Legacy,
                0,
                0,
            );
            let mut expected_random = random.clone();
            let mut group = native_resources::worldgen_region_random::AnimalGroupData::default();
            let mut expected_group = group;
            assert!(
                batch
                    .initialize_sheep([1_000_000, 0, 0], &tags, &mut random, &mut group, false)
                    .is_err()
            );
            let expected = native_resources::worldgen_region_random::finalize_sheep(
                &mut expected_random,
                &mut expected_group,
                false,
                true,
                false,
            );
            assert_eq!(
                batch
                    .initialize_sheep(position, &tags, &mut random, &mut group, false)
                    .unwrap(),
                expected
            );
            assert_eq!(group, expected_group);
            assert_eq!(random.next_long(), expected_random.next_long());
            let variants = native_resources::animal_variants::FarmAnimalSpawnVariants::load_active(
                &mut data,
                native_resources::animal_variants::FarmAnimal::Pig,
            )
            .unwrap();
            let mut random = native_resources::worldgen_region_random::RegionRandom::new(
                91,
                native_resources::density::WorldgenRandom::Legacy,
                0,
                0,
            );
            let mut expected_random = random.clone();
            let mut group = native_resources::worldgen_region_random::AnimalGroupData::default();
            let mut expected_group = group;
            assert!(
                batch
                    .initialize_farm_animal(
                        [1_000_000, 0, 0],
                        &variants,
                        &mut random,
                        &mut group,
                        false
                    )
                    .is_err()
            );
            let expected = variants
                .finalize(
                    &ResourceId::parse("minecraft:plains").unwrap(),
                    &mut expected_random,
                    &mut expected_group,
                    false,
                )
                .unwrap();
            assert_eq!(
                batch
                    .initialize_farm_animal(position, &variants, &mut random, &mut group, false)
                    .unwrap(),
                expected
            );
            assert_eq!(group, expected_group);
            assert_eq!(random.next_long(), expected_random.next_long());
            struct ConditionalPigData;
            impl ResourceProvider for ConditionalPigData {
                fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                    Ok(None)
                }
                fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                    Ok(match path {
                        "data/minecraft/pig_variant/temperate.json" => Some(br#"{"spawn_conditions":[{"priority":0}]}"#.to_vec()),
                        "data/minecraft/pig_variant/moon.json" => Some(br#"{"spawn_conditions":[{"priority":1,"condition":{"type":"minecraft:moon_brightness","range":{"min":0.9}}}]}"#.to_vec()),
                        "data/minecraft/pig_sound_variant/classic.json" | "data/minecraft/worldgen/biome/plains.json" => Some(b"{}".to_vec()),
                        _ => None,
                    })
                }
                fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                    let names: &[&str] = match folder {
                        "pig_variant" => &["minecraft:temperate", "minecraft:moon"],
                        "pig_sound_variant" => &["minecraft:classic"],
                        "worldgen/biome" => &["minecraft:plains"],
                        _ => &[],
                    };
                    names.iter().map(|id| ResourceId::parse(id)).collect()
                }
            }
            let conditional =
                native_resources::animal_variants::FarmAnimalSpawnVariants::load_active(
                    &mut ConditionalPigData,
                    native_resources::animal_variants::FarmAnimal::Pig,
                )
                .unwrap();
            let moon = native_resources::moon_phase::Environment {
                base: native_resources::moon_phase::Phase::NewMoon,
                biomes: BTreeMap::new(),
                has_biome_layer: false,
                tracks: vec![native_resources::moon_phase::Track::parse(
                    &json!({"clock":"example:clock","period_ticks":20}),
                    &json!({"keyframes":[{"ticks":0,"value":"full_moon"},{"ticks":10,"value":"new_moon"}]}),
                ).unwrap()],
            };
            let mut random = native_resources::worldgen_region_random::RegionRandom::new(
                91,
                native_resources::density::WorldgenRandom::Legacy,
                0,
                0,
            );
            let mut original = random.clone();
            let mut group = native_resources::worldgen_region_random::AnimalGroupData::default();
            assert!(
                batch
                    .initialize_farm_animal(position, &conditional, &mut random, &mut group, false)
                    .is_err()
            );
            assert_eq!(random.next_long(), original.next_long());
            assert_eq!(
                moon.sample(None, |_| Some(0)),
                Some(native_resources::moon_phase::Phase::FullMoon)
            );
            let actual = batch
                .initialize_farm_animal_with_moon(
                    position,
                    &conditional,
                    &mut random,
                    &mut group,
                    false,
                    Some(&moon),
                )
                .unwrap();
            assert_eq!(
                actual.variant,
                Some(ResourceId::parse("minecraft:temperate").unwrap())
            );
            let saved = || GeneratedEntityAddition {
                block_position: position,
                record: GeneratedEntityRecord::Saved(native_persistence::nbt::Tag::Compound(vec![
                    ("test".into(), native_persistence::nbt::Tag::Int(7)),
                ])),
            };
            assert!(
                bright
                    .record_finalized(&mut bright_planner, &mut batch, vec![])
                    .is_err()
            );
            assert!(
                bright
                    .record_finalized(
                        &mut bright_planner,
                        &mut batch,
                        vec![
                            saved(),
                            GeneratedEntityAddition {
                                block_position: [1_000_000, 0, 0],
                                record: GeneratedEntityRecord::Passenger,
                            },
                        ]
                    )
                    .is_err()
            );
            assert!(
                batch
                    .recorded_generated_entities(center)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(bright_planner.created_attempt(), Some(attempt));
            let mut expected_planner = bright_planner.clone();
            expected_planner.finish_entity(true).unwrap();
            let mut transaction_random = random.clone();
            let mut transaction_group = group;
            let mut expected_random = transaction_random.clone();
            let mut expected_group = transaction_group;
            assert!(
                bright
                    .finalize_sheep_and_record(
                        &mut bright_planner,
                        &mut batch,
                        position,
                        &tags,
                        &mut transaction_random,
                        &mut transaction_group,
                        false,
                        |_| anyhow::bail!("serialization failed"),
                    )
                    .is_err()
            );
            assert!(
                bright
                    .finalize_sheep_and_record(
                        &mut bright_planner,
                        &mut batch,
                        position,
                        &tags,
                        &mut transaction_random,
                        &mut transaction_group,
                        false,
                        |_| Ok(vec![
                            saved(),
                            GeneratedEntityAddition {
                                block_position: [1_000_000, 0, 0],
                                record: GeneratedEntityRecord::Passenger,
                            }
                        ]),
                    )
                    .is_err()
            );
            assert!(
                batch
                    .recorded_generated_entities(center)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(transaction_group, expected_group);
            assert_eq!(
                transaction_random.clone().next_long(),
                expected_random.clone().next_long()
            );
            let expected = native_resources::worldgen_region_random::finalize_sheep(
                &mut expected_random,
                &mut expected_group,
                false,
                true,
                false,
            );
            let initialized = bright
                .finalize_fresh_sheep_and_record(
                    &mut bright_planner,
                    &mut batch,
                    &tags,
                    &mut transaction_random,
                    &mut transaction_group,
                    [0, 1, 0, 2],
                )
                .unwrap();
            assert_eq!(initialized, expected);
            assert_eq!(transaction_group, expected_group);
            assert_eq!(transaction_random.next_long(), expected_random.next_long());
            assert_eq!(batch.recorded_generated_entities(center).unwrap().len(), 1);
            assert_eq!(
                batch.recorded_generated_entities(center).unwrap()[0],
                draft_fresh_sheep([0, 1, 0, 2], geometry.position, bright_pose.yaw, expected)
                    .unwrap()
            );
            assert_eq!(
                bright_planner.next(0).unwrap(),
                expected_planner.next(0).unwrap()
            );
            assert!(
                bright
                    .record_finalized(&mut bright_planner, &mut batch, vec![saved()])
                    .is_err()
            );
        }
        assert_eq!(
            batch.schedule().completed(center),
            Some(schedule::GenerationStage::Light)
        );
        let after = batch.light_snapshot([center]).unwrap();
        let after_view = batch.lit_snapshot([center]).unwrap();
        assert!(!Arc::ptr_eq(&before_view, &after_view));
        assert!(Arc::ptr_eq(
            &after_view,
            &batch.lit_snapshot([center]).unwrap()
        ));
        for y in -16..32 {
            for z in 0..16 {
                for x in 0..16 {
                    let pos = [x, y, z];
                    assert_eq!(
                        after_view.light(x, y, z, false),
                        after.block_light(pos),
                        "block light {pos:?}"
                    );
                    assert_eq!(
                        after_view.light(x, y, z, true),
                        after.sky_light(pos),
                        "sky light {pos:?}"
                    );
                }
            }
        }
        assert_eq!(before_view.light(8, 8, 8, false), Some(0));
        assert_eq!(after_view.light(8, 8, 8, false), Some(1));
        assert_eq!(
            after_view.chunks[&center].status.as_deref(),
            Some("minecraft:terrain")
        );
        assert!(!after_view.chunks[&center].block_light_correct);
        let render = batch.lit_render_snapshot([center]).unwrap();
        assert_eq!(render.light(8, 8, 8, false), Some(1));
        assert_eq!(render.light(16, 8, 8, true), Some(0));
        assert!(Arc::ptr_eq(
            &original.chunks[&ChunkPos { x: 2, z: 0 }],
            &render.chunks[&ChunkPos { x: 2, z: 0 }]
        ));
        assert!(!Arc::ptr_eq(&original.chunks[&east], &render.chunks[&east]));
        assert_eq!(after.block_light([8, 8, 8]), Some(1));
        assert_eq!(after.sky_light([8, 8, 8]), Some(0));
        assert_eq!(before.block_light([8, 8, 8]), Some(0));
        assert!(!batch.snapshot().unwrap().chunks[&center].block_light_correct);
        assert_eq!(
            batch.schedule().completed(later),
            Some(schedule::GenerationStage::Features)
        );
        let cached = batch.lit_snapshot([center]).unwrap();
        batch.request_light_initialization(later).unwrap();
        assert_eq!(
            batch.step(&mut data, &mut classify, &mut resolve).unwrap(),
            Some((later, schedule::GenerationStage::InitializeLight))
        );
        assert!(batch.is_complete());
        assert!(!Arc::ptr_eq(
            &cached,
            &batch.lit_snapshot([center]).unwrap()
        ));
        // This feature can reach the initialized eastern chunk, but its
        // actual mushroom placement stays in the new center chunk.
        let adjacent = ChunkPos { x: 3, z: 0 };
        batch.request_features(adjacent).unwrap();
        while batch
            .step(&mut data, &mut classify, &mut resolve)
            .unwrap()
            .is_some()
        {}
        assert_eq!(
            batch.schedule().completed(adjacent),
            Some(schedule::GenerationStage::Features)
        );
        assert_eq!(
            batch.snapshot().unwrap().block(56, 8, 8).unwrap().name,
            "minecraft:brown_mushroom"
        );
        let distant = ChunkPos { x: 6, z: 0 };
        let nearby: Vec<_> = (-1..=1)
            .flat_map(|dz| {
                (-1..=1).map(move |dx| ChunkPos {
                    x: distant.x + dx,
                    z: distant.z + dz,
                })
            })
            .collect();
        for &pos in &nearby {
            batch.request_features(pos).unwrap();
        }
        assert!(batch.request_light(distant).is_err());
        while batch
            .step(&mut data, &mut classify, &mut resolve)
            .unwrap()
            .is_some()
        {}
        for &pos in &nearby {
            assert_eq!(
                batch.schedule().completed(pos),
                Some(schedule::GenerationStage::Features)
            );
            batch.request_light_initialization(pos).unwrap();
            assert!(batch.request_features(ChunkPos { x: 12, z: 0 }).is_err());
        }
        while batch
            .step(&mut data, &mut classify, &mut resolve)
            .unwrap()
            .is_some()
        {}
        batch.request_light(distant).unwrap();
        assert!(batch.request_features(ChunkPos { x: 12, z: 0 }).is_err());
        while batch
            .step(&mut data, &mut classify, &mut resolve)
            .unwrap()
            .is_some()
        {}
        assert_eq!(
            batch.schedule().completed(distant),
            Some(schedule::GenerationStage::Light)
        );
        let extended = batch.light_snapshot([center]).unwrap();
        for y in -16..32 {
            for z in 0..16 {
                for x in 0..16 {
                    let pos = [x, y, z];
                    assert_eq!(extended.block_light(pos), after.block_light(pos));
                    assert_eq!(extended.sky_light(pos), after.sky_light(pos));
                }
            }
        }
        let original = batch.snapshot().unwrap();
        assert!(batch.spawned_section_data(center).is_err());
        assert!(batch.spawned_chunk_draft(center, 42, vec![]).is_err());
        assert!(batch.spawned_heightmap_data(center).is_err());
        assert!(batch.spawned_block_entity_data(center).is_err());
        assert!(batch.spawned_tick_data(center).is_err());
        assert!(batch.spawned_postprocessing_data(center).is_err());
        assert!(batch.begin_spawned_postprocessing(center).is_err());
        assert!(batch.request_spawn_without_mobs(center, true).is_err());
        assert_eq!(
            batch.schedule().completed(center),
            Some(schedule::GenerationStage::Light)
        );
        assert!(
            batch
                .publish_completed_spawn(
                    center,
                    &[
                        GeneratedEntityAddition {
                            block_position: [8, 16, 8],
                            record: GeneratedEntityRecord::Saved(
                                native_persistence::nbt::Tag::Compound(vec![])
                            )
                        },
                        GeneratedEntityAddition {
                            block_position: [1_000_000, 0, 0],
                            record: GeneratedEntityRecord::Passenger
                        },
                    ]
                )
                .is_err()
        );
        assert_eq!(batch.recorded_generated_entities(center).unwrap().len(), 1);
        assert_eq!(
            batch.schedule().completed(center),
            Some(schedule::GenerationStage::Light)
        );
        assert!(batch.is_complete());
        let sheep_tags =
            native_resources::worldgen_region_random::SheepBiomeTags::load(&mut data).unwrap();
        let empty = BTreeSet::new();
        let inputs = SheepSpawnInputs {
            border: crate::respawn::RespawnBorder {
                min_x: -100.0,
                max_x: 100.0,
                min_z: -100.0,
                max_z: 100.0,
            },
            prevent_inside: &empty,
            height_tags: &mob_height_tags,
            ground_tags: &ground_spawn_tags,
            biome_tags: &sheep_tags,
            has_ceiling: false,
        };
        let mut unsupported = native_resources::mob_spawns::CreatureSpawns::default();
        unsupported.apply(native_resources::mob_spawns::CreatureSpawnLayer::from_attributes(
            &json!({"gameplay/natural_mob_spawns":{"spawns_by_category":{"creature":[{"type":"minecraft:pig","count":1,"weight":1}]},"spawn_costs":{}}}), |_| Some(false),
        ).unwrap().unwrap());
        let mut unknown =
            GeneratedSheepSpawner::new(&batch, center, 0.999_999_9, unsupported, inputs).unwrap();
        let mut no_uuid =
            || -> Result<[i32; 4]> { anyhow::bail!("unsupported creature was constructed") };
        for _ in 0..2 {
            assert!(
                unknown
                    .advance(&mut batch, &mut no_uuid)
                    .unwrap_err()
                    .to_string()
                    .contains("unsupported generated creature")
            );
        }
        let probability = [0.5, 0.75, 0.9, 0.99]
            .into_iter()
            .find(|&probability| {
                let mut planner = batch
                    .plan_creature_spawning(center, true, probability, mob_spawns.clone())
                    .unwrap();
                matches!(
                    planner.next(1).unwrap(),
                    native_resources::worldgen_mob_spawner::CreatureSpawnProgress::Attempt(_)
                )
            })
            .expect("seed must produce a sheep group");
        struct TimedData<'a> {
            base: &'a mut FeatureData,
            dimension: Value,
            timeline: Value,
        }
        impl ResourceProvider for TimedData<'_> {
            fn read_asset(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                self.base.read_asset(path)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                match path {
                    "data/example/dimension_type/test.json" => {
                        Ok(Some(serde_json::to_vec(&self.dimension)?))
                    }
                    "data/example/timeline/test.json" => {
                        Ok(Some(serde_json::to_vec(&self.timeline)?))
                    }
                    _ => self.base.read_data(path),
                }
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                self.base.list_data(folder)
            }
        }
        let mut static_attributes = attributes.clone();
        static_attributes["gameplay/creature_world_gen_spawn_probability"] = json!(probability);
        let mut timed = TimedData {
            base: &mut data,
            dimension: json!({"attributes":static_attributes,"timelines":["example:test"]}),
            timeline: json!({"clock":"example:clock","period_ticks":20,"tracks":{
                "gameplay/creature_world_gen_spawn_probability":{"keyframes":[{"ticks":0,"value":0.0}]}
            }}),
        };
        let categories = resources.vanilla_entity_category_registry().unwrap();
        let environment =
            native_resources::creature_timeline::CreatureSpawnEnvironment::load_with_registry(
                &mut timed,
                "example:test",
                &categories,
            )
            .unwrap();
        assert!(environment.sample_layers(|_| None).is_err());
        let mut driver = GeneratedSheepSpawner::from_verified_environment(
            &batch,
            &mut timed,
            center,
            &environment,
            &categories,
            inputs,
        )
        .unwrap();
        let mut stale =
            GeneratedSheepSpawner::new(&batch, center, probability, mob_spawns.clone(), inputs)
                .unwrap();
        assert!(driver.schedule_spawn(&mut batch).is_err());
        let mut light = native_world::generation_light::VisibleLightSnapshot::new(true, false);
        light.insert_complete_column(
            center,
            native_world::generation_light::VisibleLightColumn::new(
                BTreeMap::from([(1, Arc::new([0xff; native_world::loaded::LIGHT_BYTES]))]),
                BTreeMap::new(),
            ),
        );
        driver.set_rule_light_for_test(center, light.clone());
        for (name, species) in [
            ("pig", native_resources::animal_variants::FarmAnimal::Pig),
            ("cow", native_resources::animal_variants::FarmAnimal::Cow),
            (
                "chicken",
                native_resources::animal_variants::FarmAnimal::Chicken,
            ),
        ] {
            let mut spawns = native_resources::mob_spawns::CreatureSpawns::default();
            spawns.apply(native_resources::mob_spawns::CreatureSpawnLayer::from_attributes(
                &json!({"gameplay/natural_mob_spawns":{"spawns_by_category":{"creature":[{"type":format!("minecraft:{name}"),"count":1,"weight":1}]},"spawn_costs":{}}}), |_| Some(false),
            ).unwrap().unwrap());
            let mut farm =
                GeneratedSheepSpawner::new(&batch, center, 0.999_999_9, spawns, inputs).unwrap();
            let variants = Arc::new(
                native_resources::animal_variants::FarmAnimalSpawnVariants::load_active(
                    &mut resources,
                    species,
                )
                .unwrap(),
            );
            farm.enable_farm_animal(variants).unwrap();
            farm.set_rule_light_for_test(center, light.clone());
            let mut constructed = 0;
            let mut construct = |id: &ResourceId| {
                assert_eq!(id.path, name);
                constructed += 1;
                Ok(FreshCreatureConstruction {
                    uuid: [0, 2, 0, constructed],
                    chicken_egg_time: (name == "chicken").then_some(if constructed == 1 {
                        5999
                    } else {
                        6000
                    }),
                })
            };
            let mut prepared = false;
            let mut invalid_timer_rejected = false;
            for _ in 0..10_000 {
                match farm.advance_with_construction(&mut batch, &mut construct) {
                    Err(error) if name == "chicken" && !invalid_timer_rejected => {
                        assert!(
                            error
                                .to_string()
                                .contains("invalid constructed chicken egg timer")
                        );
                        invalid_timer_rejected = true;
                    }
                    Err(error) => panic!("unexpected {name} spawn error: {error:#}"),
                    Ok(SheepSpawnProgress::Prepared(_)) => {
                        prepared = true;
                        break;
                    }
                    Ok(SheepSpawnProgress::Finished) => break,
                    Ok(SheepSpawnProgress::Pending | SheepSpawnProgress::Rejected) => {}
                }
            }
            assert!(prepared, "no {name} was prepared");
            assert_eq!(invalid_timer_rejected, name == "chicken");
            let [addition] = farm.prepared_additions() else {
                panic!("unexpected pending animal count")
            };
            let GeneratedEntityRecord::Saved(tag) = &addition.record else {
                panic!("animal was not saved")
            };
            assert!(
                matches!(tag.get("id"), Some(native_persistence::nbt::Tag::String(id)) if id.matches(&format!("minecraft:{name}")))
            );
            if name == "chicken" {
                assert_eq!(
                    tag.get("EggLayTime"),
                    Some(&native_persistence::nbt::Tag::Int(6000))
                );
            }
            drop(farm);
            assert_eq!(batch.recorded_generated_entities(center).unwrap().len(), 1);
        }
        let mut abandoned =
            GeneratedSheepSpawner::new(&batch, center, probability, mob_spawns.clone(), inputs)
                .unwrap();
        abandoned.set_rule_light_for_test(center, light);
        let mut next_uuid = 10;
        let mut uuid = || {
            let value = [0, 1, 0, next_uuid];
            next_uuid += 1;
            Ok(value)
        };
        let mut staged = false;
        for _ in 0..10_000 {
            match abandoned.advance(&mut batch, &mut uuid).unwrap() {
                SheepSpawnProgress::Prepared(_) => {
                    staged = true;
                    break;
                }
                SheepSpawnProgress::Finished => break,
                SheepSpawnProgress::Pending | SheepSpawnProgress::Rejected => {}
            }
        }
        assert!(staged);
        drop(abandoned);
        assert_eq!(batch.recorded_generated_entities(center).unwrap().len(), 1);
        let mut prepared = 0;
        let mut finished = false;
        for _ in 0..10_000 {
            match driver.advance(&mut batch, &mut uuid).unwrap() {
                SheepSpawnProgress::Prepared(_) => prepared += 1,
                SheepSpawnProgress::Finished => {
                    finished = true;
                    break;
                }
                SheepSpawnProgress::Pending | SheepSpawnProgress::Rejected => {}
            }
        }
        assert!(finished && prepared > 0);
        assert_eq!(batch.recorded_generated_entities(center).unwrap().len(), 1);
        driver.schedule_spawn(&mut batch).unwrap();
        assert_eq!(
            batch.recorded_generated_entities(center).unwrap().len(),
            1 + prepared
        );
        assert!(stale.advance(&mut batch, &mut uuid).is_err());
        assert!(driver.schedule_spawn(&mut batch).is_err());
        assert_eq!(
            batch.step(&mut data, &mut classify, &mut resolve).unwrap(),
            Some((center, schedule::GenerationStage::Spawn))
        );
        assert!(batch.is_complete());
        assert!(Arc::ptr_eq(&original, &batch.snapshot().unwrap()));
        let heightmaps = batch.spawned_heightmap_data(center).unwrap();
        let draft = batch.spawned_chunk_draft(center, 42, vec![]).unwrap();
        let recorded_draft = batch.spawned_recorded_chunk_draft(center, 42).unwrap();
        let native_persistence::nbt::Tag::List { values, .. } =
            recorded_draft.value.get("entities").unwrap()
        else {
            panic!("missing generated entities")
        };
        assert_eq!(
            values.len(),
            batch.recorded_generated_entities(center).unwrap().len()
        );
        assert!(values.len() > 1);
        assert_eq!(
            values[0].get("id"),
            Some(&native_persistence::nbt::Tag::String(
                "minecraft:sheep".into()
            ))
        );
        assert_eq!(
            values[0].get("UUID"),
            Some(&native_persistence::nbt::Tag::IntArray(vec![0, 1, 0, 2]))
        );
        assert_ne!(draft, recorded_draft);
        assert_eq!(
            draft.value.get("Status"),
            Some(&native_persistence::nbt::Tag::String(
                "minecraft:spawn".into()
            ))
        );
        assert_eq!(
            draft.value.get("LastUpdate"),
            Some(&native_persistence::nbt::Tag::Long(42))
        );
        assert!(draft.value.get("isLightOn").is_none());
        let native_persistence::nbt::Tag::List {
            values: entities, ..
        } = batch.spawned_block_entity_data(center).unwrap()
        else {
            panic!("missing block entities")
        };
        assert!(entities.is_empty());
        assert!(heightmaps.get("WORLD_SURFACE_WG").is_some());
        assert!(heightmaps.get("OCEAN_FLOOR_WG").is_some());
        let marks = batch.spawned_postprocessing_data(center).unwrap();
        let marks = native_persistence::postprocessing::decode(&marks, 0, 16).unwrap();
        assert_eq!(marks.sections().len(), 1);
        struct TracePostprocessing(Vec<[i32; 3]>);
        impl postprocessing::PostprocessingWorld for TracePostprocessing {
            type State = ();
            type Fluid = ();
            fn block(&mut self, pos: [i32; 3]) -> anyhow::Result<()> {
                self.0.push(pos);
                Ok(())
            }
            fn fluid(&mut self, _: &()) -> anyhow::Result<Option<()>> {
                Ok(None)
            }
            fn tick_fluid(&mut self, _: [i32; 3], _: &(), _: &()) -> anyhow::Result<()> {
                unreachable!()
            }
            fn is_liquid_block(&mut self, _: &()) -> anyhow::Result<bool> {
                Ok(false)
            }
            fn tick_liquid_block(&mut self, _: [i32; 3], _: &()) -> anyhow::Result<()> {
                unreachable!()
            }
            fn update_neighbor_shapes(&mut self, _: [i32; 3], _: &()) -> anyhow::Result<()> {
                Ok(())
            }
            fn set_block(&mut self, _: [i32; 3], _: &(), _: i32) -> anyhow::Result<()> {
                unreachable!()
            }
            fn clear_processed_section(&mut self, _: usize) -> anyhow::Result<()> {
                Ok(())
            }
        }
        impl postprocessing::PostprocessingChunk for TracePostprocessing {
            fn pending_block_entity_positions(&mut self) -> anyhow::Result<Vec<[i32; 3]>> {
                Ok(Vec::new())
            }
            fn promote_pending_block_entity(&mut self, _: [i32; 3]) -> anyhow::Result<()> {
                unreachable!()
            }
            fn clear_pending_block_entities(&mut self) -> anyhow::Result<()> {
                Ok(())
            }
            fn apply_upgrade_data(&mut self) -> anyhow::Result<()> {
                Ok(())
            }
        }
        let expected: Vec<_> = marks
            .sections()
            .iter()
            .enumerate()
            .flat_map(|(section, values)| values.iter().map(move |&packed| (section, packed)))
            .map(|(section, packed)| marks.unpack(section, packed, center.x, center.z).unwrap())
            .collect();
        let mut converted = batch
            .begin_converted_postprocessing_region([center], 42, 10)
            .unwrap();
        let mut trace = TracePostprocessing(Vec::new());
        while !converted
            .tasks
            .get_mut(&center)
            .unwrap()
            .poll(&mut trace, 1)
            .unwrap()
        {}
        assert_eq!(trace.0, expected);
        assert!(batch.begin_spawned_postprocessing(distant).is_err());
        assert!(
            batch
                .begin_converted_postprocessing_region([center, center], 42, 10)
                .is_err()
        );
        assert!(
            batch
                .begin_converted_postprocessing_region([center, distant], 42, 10)
                .is_err()
        );
        let (block_ticks, fluid_ticks) = batch.spawned_tick_data(center).unwrap();
        let native_persistence::nbt::Tag::List { values: ticks, .. } = block_ticks else {
            panic!("missing block ticks")
        };
        assert_eq!(ticks.len(), 1);
        assert_eq!(
            ticks[0].get("i"),
            Some(&native_persistence::nbt::Tag::String(
                "minecraft:brown_mushroom".into()
            ))
        );
        assert_eq!(
            ticks[0].get("t"),
            Some(&native_persistence::nbt::Tag::Int(0))
        );
        let saved = converted.ticks.chunk(center).unwrap().blocks.pack(42);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].kind, "minecraft:brown_mushroom");
        assert_eq!(saved[0].delay, 0);
        assert!(
            converted
                .ticks
                .chunk(center)
                .unwrap()
                .blocks
                .peek()
                .is_none()
        );
        assert_eq!(
            converted
                .ticks
                .schedule(
                    chunk_ticks::TickRegistry::Block,
                    &saved[0].kind,
                    saved[0].position,
                    1,
                    0
                )
                .unwrap(),
            chunk_ticks::ScheduleOutcome::Duplicate
        );
        assert_eq!(converted.ticks.next_sub_tick(), 11);
        let blocks = &mut converted.ticks.chunk_mut(center).unwrap().blocks;
        blocks.unpack(42);
        let activated = blocks.poll().unwrap();
        assert_eq!(activated.position, saved[0].position);
        assert_eq!(activated.trigger, 42);
        assert_eq!(activated.sub_tick, -1);
        assert!(blocks.poll().is_none());
        let original = batch.snapshot().unwrap();
        assert!(
            batch
                .begin_generated_postprocessing_with_neighbors([center, center], [center], 42, 10)
                .is_err()
        );
        assert!(
            batch
                .begin_generated_postprocessing_with_neighbors([center], [center, center], 42, 10)
                .is_err()
        );
        assert!(
            batch
                .begin_generated_postprocessing_with_neighbors([distant], [center], 42, 10)
                .is_err()
        );
        let mut generated = batch
            .begin_generated_postprocessing_with_neighbors([center], [center], 42, 10)
            .unwrap();
        assert_eq!(
            generated.entity_candidates[&center]
                .as_deref()
                .map(Vec::as_slice),
            Some(batch.recorded_generated_entities(center).unwrap())
        );
        while !generated.poll(center, 4).unwrap() {}
        let mut processed = generated.clone().finish().unwrap();
        assert!(Arc::ptr_eq(&original, &processed.world));
        assert!(processed.edits.is_empty());
        assert!(processed.light_checks.is_empty());
        assert_eq!(processed.ticks().registration_order(), &[center]);
        match batch
            .complete_generated_entity_records_shared(center)
            .unwrap()
        {
            Some(records) => {
                let snapshot = batch
                    .postprocessed_complete_entity_records(&processed)
                    .unwrap();
                assert_eq!(snapshot.len(), 1);
                assert_eq!(snapshot[&center], records);
            }
            None => assert!(
                batch
                    .postprocessed_complete_entity_records(&processed)
                    .is_err()
            ),
        }
        let mut disabled_drops = generated.clone().finish().unwrap();
        disabled_drops
            .set_block_drops_for_test(test_generated_drops(glam::IVec3::new(8, 8, 8), false));
        assert!(
            batch
                .postprocessed_chunk_components(&disabled_drops, [center])
                .is_ok()
        );
        let error = batch
            .postprocessed_region_drafts(&disabled_drops, [center], 0)
            .err()
            .unwrap();
        assert!(error.to_string().contains("random-stream save integration"));
        for error in [
            batch.converted_region_drafts(&disabled_drops, 0).err(),
            batch
                .prepare_structure_region_drafts(&disabled_drops, [center], 0)
                .err(),
            batch
                .prepare_converted_structure_region_drafts(&disabled_drops, 0)
                .err(),
        ] {
            assert!(
                error
                    .unwrap()
                    .to_string()
                    .contains("random-stream save integration")
            );
        }
        let mut enabled_drops = generated.finish().unwrap();
        enabled_drops
            .set_block_drops_for_test(test_generated_drops(glam::IVec3::new(8, 8, 8), true));
        assert!(
            batch
                .postprocessed_chunk_components(&enabled_drops, [center])
                .is_err()
        );
        let mut captured = processed
            .ticks()
            .captured_indexed_queue(chunk_ticks::TickRegistry::Block, &[center])
            .unwrap();
        let due = captured.collect_due(42, 65_536, |_| true);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].kind, "minecraft:brown_mushroom");
        assert_eq!(due[0].position, saved[0].position);
        let light = batch.postprocessed_light_snapshot(&processed).unwrap();
        let spawn_light = batch.light_snapshot([center]).unwrap();
        assert_eq!(
            light.block_light([8, 8, 8]),
            spawn_light.block_light([8, 8, 8])
        );
        assert_eq!(light.sky_light([8, 8, 8]), spawn_light.sky_light([8, 8, 8]));
        let postprocessed_sections = batch
            .postprocessed_sections_data(&processed, [center])
            .unwrap()
            .remove(&center)
            .unwrap();
        let poi = batch
            .postprocessed_missing_poi_snapshot(&processed, [center])
            .unwrap();
        assert!(poi[&center].is_none());
        assert!(
            batch
                .postprocessed_missing_poi_snapshot(&processed, [center, center])
                .is_err()
        );
        assert!(
            batch
                .postprocessed_missing_poi_snapshot(&processed, [distant])
                .is_err()
        );
        assert_eq!(
            postprocessed_sections,
            batch.spawned_section_data(center).unwrap()
        );
        let mut components = batch
            .postprocessed_chunk_components(&processed, [center])
            .unwrap();
        let component = components.remove(&center).unwrap();
        assert!(components.is_empty());
        let mut drafts = batch
            .postprocessed_chunk_drafts(&processed, [center])
            .unwrap();
        let full = drafts.remove(&center).unwrap();
        assert_eq!(
            full.chunk.value.get("Status"),
            Some(&native_persistence::nbt::Tag::String(
                "minecraft:full".into()
            ))
        );
        assert_eq!(
            full.chunk.value.get("LastUpdate"),
            Some(&native_persistence::nbt::Tag::Long(42))
        );
        assert_eq!(
            full.chunk.value.get("isLightOn"),
            Some(&native_persistence::nbt::Tag::Byte(1))
        );
        assert!(full.chunk.value.get("entities").is_none());
        // Exercise structure serialization through both actual chunk draft paths.
        let structure_id = ResourceId::parse("example:treasure").unwrap();
        let point = [center.x * 16 + 9, 8, center.z * 16 + 9];
        let structure = native_resources::structure_start::SimpleStructureStart {
            kind: native_resources::structure_start::SimpleStructureKind::BuriedTreasure,
            chunk: [center.x, center.z],
            generation_point: [center.x * 16 + 8, 8, center.z * 16 + 8],
            orientation: None,
            bounds: native_core::beardifier::BoundingBox::new(point, point).unwrap(),
            terrain_adjustment: native_core::beardifier::TerrainAdjustment::None,
        };
        let bounds = structure_references::StructureStartBounds::from_simple(
            structure_id.clone(),
            &structure,
        )
        .unwrap();
        let references =
            structure_references::collect_ordered_structure_references(center, |source| {
                Ok(if source == center {
                    vec![bounds.clone()]
                } else {
                    vec![]
                })
            })
            .unwrap();
        let mut starts = BTreeMap::new();
        for x in center.x - 8..=center.x + 8 {
            for z in center.z - 8..=center.z + 8 {
                starts.insert(ChunkPos { x, z }, BTreeMap::new());
            }
        }
        starts.insert(center, BTreeMap::from([(structure_id, structure)]));
        batch.set_structure_stages_for_test(Some(structure_batch::PreparedStructureStages {
            starts,
            ocean_starts: BTreeMap::new(),
            mineshafts: BTreeMap::new(),
            jigsaw_starts: BTreeMap::new(),
            ruined_portal_starts: BTreeMap::new(),
            shipwreck_starts: BTreeMap::new(),
            huts: BTreeMap::new(),
            references: BTreeMap::from([(center, references)]),
            terrain: BTreeMap::new(),
        }));
        let structure_nbt = batch.structure_data(center).unwrap();
        let spawn_with_structures = batch.spawned_chunk_draft(center, 42, vec![]).unwrap();
        assert_eq!(
            spawn_with_structures.value.get("structures"),
            Some(&structure_nbt)
        );
        let full_with_structures = batch
            .postprocessed_chunk_drafts(&processed, [center])
            .unwrap()
            .remove(&center)
            .unwrap();
        assert_eq!(
            full_with_structures.chunk.value.get("structures"),
            Some(&structure_nbt)
        );
        assert!(full_with_structures.entity_records.is_none());
        assert!(
            batch
                .postprocessed_region_drafts(&processed, [center], 0)
                .is_err()
        );
        // Exercise mineshaft metadata through the same chunk draft paths.
        let mine_id = ResourceId::parse("minecraft:mineshaft").unwrap();
        let x = center.x * 16 + 2;
        let z = center.z * 16 + 2;
        let piece = native_resources::mineshaft::MineshaftGraphPiece {
            bounds: native_core::beardifier::BoundingBox::new([x, 1, z], [x + 8, 6, z + 8])
                .unwrap(),
            direction: None,
            depth: 0,
            kind: native_resources::mineshaft::MineshaftGraphPieceKind::Room { entrances: vec![] },
        };
        let mine = mineshaft::PreparedStart {
            chunk: [center.x, center.z],
            generation_point: [x + 6, 1, z - 2],
            terrain_adjustment: native_core::beardifier::TerrainAdjustment::None,
            variant: native_resources::mineshaft::MineshaftVariant::Normal,
            pieces: vec![
                SavedMineshaftPiece::capture(
                    &piece,
                    native_resources::mineshaft::MineshaftVariant::Normal,
                    false,
                )
                .unwrap(),
            ],
        };
        let bounds = mine.reference_bounds(mine_id.clone()).unwrap();
        let refs = structure_references::collect_ordered_structure_references(center, |source| {
            Ok(if source == center {
                vec![bounds.clone()]
            } else {
                vec![]
            })
        })
        .unwrap();
        let mut starts = BTreeMap::new();
        for sx in center.x - 8..=center.x + 8 {
            for sz in center.z - 8..=center.z + 8 {
                starts.insert(ChunkPos { x: sx, z: sz }, BTreeMap::new());
            }
        }
        let expected = mine.to_tag(&mine_id).unwrap();
        batch.set_structure_stages_for_test(Some(structure_batch::PreparedStructureStages {
            starts,
            ocean_starts: BTreeMap::new(),
            mineshafts: BTreeMap::from([(center, BTreeMap::from([(mine_id, mine)]))]),
            jigsaw_starts: BTreeMap::new(),
            ruined_portal_starts: BTreeMap::new(),
            shipwreck_starts: BTreeMap::new(),
            huts: BTreeMap::new(),
            references: BTreeMap::from([(center, refs)]),
            terrain: BTreeMap::new(),
        }));
        assert!(batch.structure_starts(center).is_none());
        assert!(batch.mineshaft_starts(center).is_some());
        let mine_data = batch.structure_data(center).unwrap();
        assert_eq!(
            mine_data
                .get("starts")
                .and_then(|v| v.get("minecraft:mineshaft")),
            Some(&expected)
        );
        assert_eq!(
            batch
                .spawned_chunk_draft(center, 42, vec![])
                .unwrap()
                .value
                .get("structures"),
            Some(&mine_data)
        );
        assert_eq!(
            batch
                .postprocessed_chunk_drafts(&processed, [center])
                .unwrap()[&center]
                .chunk
                .value
                .get("structures"),
            Some(&mine_data)
        );
        batch.set_structure_stages_for_test(None);
        assert_eq!(full.entity_records, component.entity_records);
        let expected_entities = full.entity_records.as_ref().map(|records| {
            native_persistence::generated_chunk::assemble_entity_chunk(center, records).unwrap()
        });
        assert_eq!(full.entity_chunk, expected_entities);
        assert_eq!(component.sections, postprocessed_sections);
        assert_eq!(
            component.heightmaps,
            processed.heightmaps[&center].to_tag().unwrap()
        );
        assert_eq!(
            component.block_entities,
            batch.spawned_block_entity_data(center).unwrap()
        );
        assert_eq!(
            component.entity_records.as_deref(),
            batch
                .complete_generated_entity_records_shared(center)
                .unwrap()
                .as_deref()
        );
        let native_persistence::nbt::Tag::List {
            values: saved_blocks,
            ..
        } = component.block_ticks
        else {
            panic!("missing level block ticks")
        };
        assert_eq!(saved_blocks.len(), 1);
        assert_eq!(
            saved_blocks[0].get("i"),
            Some(&native_persistence::nbt::Tag::String(
                "minecraft:brown_mushroom".into()
            ))
        );
        assert_eq!(
            saved_blocks[0].get("t"),
            Some(&native_persistence::nbt::Tag::Int(0))
        );
        let native_persistence::nbt::Tag::List {
            values: saved_fluids,
            ..
        } = component.fluid_ticks
        else {
            panic!("missing level fluid ticks")
        };
        assert!(saved_fluids.is_empty());
        assert!(
            batch
                .postprocessed_sections_data(&processed, [distant])
                .is_err()
        );
        assert!(
            batch
                .postprocessed_sections_data(&processed, [center, center])
                .is_err()
        );
        assert!(batch.postprocessed_sections_data(&processed, []).is_err());
        // Exercise the encoder with a changed block and its queued light check.
        let mut changed_world = (*processed.world).clone();
        let air = native_world::loaded::BlockState {
            name: "minecraft:air".into(),
            properties: Default::default(),
        };
        assert_eq!(
            native_world::block_light::same_light_behavior(
                changed_world.block(8, 8, 8).unwrap(),
                &air
            ),
            Some(false)
        );
        let air_id = changed_world.intern_state(air);
        let previous_id = changed_world.block_id(8, 8, 8).unwrap();
        assert!(changed_world.set_block_id(8, 8, 8, air_id).unwrap());
        processed.world = Arc::new(changed_world);
        processed.sealed_world = Arc::clone(&processed.world);
        processed
            .light_checks
            .push(native_world::loaded::BlockPosition { x: 8, y: 8, z: 8 });
        processed.sealed_checks = processed.light_checks.clone();
        processed
            .edits
            .push(native_world::loaded::BlockPosition { x: 8, y: 8, z: 8 });
        processed.sealed_edits = processed.edits.clone();
        processed.edit_states.push((previous_id, air_id));
        let changed_components = batch
            .postprocessed_chunk_components(&processed, [center])
            .unwrap();
        assert_eq!(
            changed_components[&center].block_entities,
            batch.spawned_block_entity_data(center).unwrap()
        );
        let changed_sections = batch
            .postprocessed_sections_data(&processed, [center])
            .unwrap()
            .remove(&center)
            .unwrap();
        let changed = native_persistence::palette::decode_sections(
            &native_persistence::nbt::Tag::Compound(vec![("sections".into(), changed_sections)]),
        )
        .unwrap();
        let updated_light = batch.postprocessed_light_snapshot(&processed).unwrap();
        let rendered = batch
            .postprocessed_render_snapshot(&processed, [center])
            .unwrap();
        assert_eq!(rendered.block(8, 8, 8).unwrap().name, "minecraft:air");
        assert_eq!(
            rendered.light(8, 8, 8, false),
            updated_light.block_light([8, 8, 8])
        );
        assert!(rendered.chunks.contains_key(&ChunkPos { x: -1, z: -1 }));
        assert!(
            batch
                .postprocessed_render_snapshot(&processed, [distant])
                .is_err()
        );
        let section_light = changed
            .iter()
            .find(|section| section.y == 0)
            .unwrap()
            .block_light
            .as_ref()
            .unwrap();
        let nibble_index = 8 + 8 * 16 + 8 * 256;
        let encoded_light = (section_light[nibble_index / 2] >> (4 * (nibble_index % 2))) & 15;
        assert_eq!(Some(encoded_light), updated_light.block_light([8, 8, 8]));
        assert_ne!(
            updated_light.block_light([8, 8, 8]),
            spawn_light.block_light([8, 8, 8])
        );
        assert_eq!(
            changed
                .iter()
                .find(|section| section.y == 0)
                .unwrap()
                .blocks
                .as_ref()
                .unwrap()
                .block(8, 8, 8)
                .unwrap()
                .name
                .to_string_lossy(),
            "minecraft:air"
        );
        assert_eq!(
            original.block(8, 8, 8).unwrap().name,
            "minecraft:brown_mushroom"
        );
        let mut chest_world = (*processed.world).clone();
        let chest = native_world::loaded::BlockState {
            name: "minecraft:chest".into(),
            properties: resources
                .vanilla_generated_block_registry()
                .unwrap()
                .default_properties("minecraft:chest")
                .unwrap(),
        };
        let chest_id = chest_world.intern_state(chest);
        assert!(chest_world.set_block_id(8, 8, 8, chest_id).unwrap());
        processed.world = Arc::new(chest_world);
        processed.sealed_world = Arc::clone(&processed.world);
        let error = batch
            .postprocessed_chunk_components(&processed, [center])
            .err()
            .expect("changed block entity must be rejected");
        assert!(format!("{error:#}").contains("postprocessing changed a block entity"));
        processed.world = Arc::clone(&original);
        processed.sealed_world = Arc::clone(&original);
        processed.light_checks.clear();
        processed.sealed_checks.clear();
        processed.edits.clear();
        processed.sealed_edits.clear();
        processed.edit_states.clear();
        processed
            .edits
            .push(native_world::loaded::BlockPosition { x: 8, y: 8, z: 8 });
        assert!(
            batch
                .postprocessed_chunk_components(&processed, [center])
                .is_err()
        );
        processed.edits.clear();
        processed
            .light_checks
            .push(native_world::loaded::BlockPosition { x: 8, y: 8, z: 8 });
        assert!(batch.postprocessed_light_snapshot(&processed).is_err());
        assert!(
            batch
                .postprocessed_render_snapshot(&processed, [center])
                .is_err()
        );
        assert!(
            batch
                .postprocessed_missing_poi_snapshot(&processed, [center])
                .is_err()
        );
        assert!(
            batch
                .postprocessed_sections_data(&processed, [center])
                .is_err()
        );
        processed.light_checks.clear();
        let revision = processed.batch_revision;
        processed.batch_revision = revision.map(|value| value.wrapping_add(1));
        assert!(batch.postprocessed_light_snapshot(&processed).is_err());
        processed.batch_revision = revision;
        processed.chunks.clear();
        assert!(batch.postprocessed_light_snapshot(&processed).is_err());
        processed.chunks.insert(center);
        assert_eq!(
            processed.heightmaps[&center].to_tag().unwrap(),
            batch.converted_full_heightmap_data(center).unwrap()
        );
        assert_eq!(
            processed.ticks.chunk(center).unwrap().blocks.pack(42),
            saved
        );
        let native_persistence::nbt::Tag::List { values: ticks, .. } = fluid_ticks else {
            panic!("missing fluid ticks")
        };
        assert!(ticks.is_empty());
        let sections = batch.spawned_section_data(center).unwrap();
        let decoded = native_persistence::palette::decode_sections(
            &native_persistence::nbt::Tag::Compound(vec![("sections".into(), sections)]),
        )
        .unwrap();
        let build = decoded.iter().find(|section| section.y == 0).unwrap();
        assert_eq!(
            build
                .blocks
                .as_ref()
                .unwrap()
                .block(8, 8, 8)
                .unwrap()
                .name
                .to_string_lossy(),
            "minecraft:brown_mushroom"
        );
        assert_eq!(
            build
                .biomes
                .as_ref()
                .unwrap()
                .biome(0, 0, 0)
                .unwrap()
                .to_string_lossy(),
            "minecraft:plains"
        );
        assert!(build.block_light.is_some());
        assert!(decoded.iter().all(|section| section.sky_light.is_none()));
        let spawn_light = batch.light_snapshot([center]).unwrap();
        for y in -16..32 {
            for z in 0..16 {
                for x in 0..16 {
                    let pos = [x, y, z];
                    assert_eq!(spawn_light.block_light(pos), extended.block_light(pos));
                    assert_eq!(spawn_light.sky_light(pos), extended.sky_light(pos));
                }
            }
        }
        // Retain a postprocessing edit while extending the original batch far
        // outside every previously generated chunk and active light halo.
        let mut edited = (*processed.world).clone();
        let air = edited.intern_state(native_world::loaded::BlockState {
            name: "minecraft:air".into(),
            properties: Default::default(),
        });
        let previous_id = edited.block_id(8, 8, 8).unwrap();
        assert!(edited.set_block_id(8, 8, 8, air).unwrap());
        processed.world = Arc::new(edited);
        processed.sealed_world = Arc::clone(&processed.world);
        let position = native_world::loaded::BlockPosition { x: 8, y: 8, z: 8 };
        processed.edits.push(position);
        processed.sealed_edits.push(position);
        processed.edit_states.push((previous_id, air));
        processed.light_checks.push(position);
        processed.sealed_checks.push(position);
        let checkpoint = batch
            .checkpoint_postprocessing_expansion(&processed)
            .unwrap();
        let old_world = Arc::clone(&processed.world);
        processed.edits.push(position);
        assert!(
            batch
                .rebase_postprocessing_after_expansion(&mut processed, &checkpoint)
                .is_err()
        );
        assert!(Arc::ptr_eq(&old_world, &processed.world));
        processed.edits.pop();
        let far = ChunkPos { x: 64, z: 0 };
        batch.request_features(far).unwrap();
        while batch
            .step(&mut data, &mut classify, &mut resolve)
            .unwrap()
            .is_some()
        {}
        batch.request_spawn_without_mobs(distant, false).unwrap();
        while batch
            .step(&mut data, &mut classify, &mut resolve)
            .unwrap()
            .is_some()
        {}
        // A preview must include both the processed target and the converted
        // neighbor, preserving the neighbor's unprocessed work and live ticks.
        let pending_marks = batch.spawned_postprocessing_data(distant).unwrap();
        let mut mixed = batch
            .begin_generated_postprocessing_with_neighbors([center], [center, distant], 42, 10)
            .unwrap();
        assert!(
            batch
                .converted_chunk_drafts(&mut mixed, [center, distant])
                .is_err()
        );
        while !mixed.poll(center, 256).unwrap() {}
        let tick_position = [distant.x * 16 + 1, 8, distant.z * 16 + 1];
        mixed
            .region
            .ticks
            .schedule(
                chunk_ticks::TickRegistry::Block,
                "minecraft:stone",
                tick_position,
                4,
                0,
            )
            .unwrap();
        assert!(batch.converted_chunk_drafts(&mut mixed, [center]).is_err());
        assert!(
            batch
                .converted_chunk_drafts(&mut mixed, [center, center, distant])
                .is_err()
        );
        let drafts = batch
            .converted_chunk_drafts(&mut mixed, [center, distant])
            .unwrap();
        assert_eq!(drafts.len(), 2);
        let neighbor = &drafts[&distant].chunk;
        assert_eq!(
            neighbor.value.get("Status"),
            Some(&native_persistence::nbt::Tag::String(
                "minecraft:full".into()
            ))
        );
        assert_eq!(neighbor.value.get("PostProcessing"), Some(&pending_marks));
        let Some(native_persistence::nbt::Tag::List { values: ticks, .. }) =
            neighbor.value.get("block_ticks")
        else {
            panic!("missing block ticks")
        };
        assert!(ticks.iter().any(|tick| tick.get("i")
            == Some(&native_persistence::nbt::Tag::String(
                "minecraft:stone".into()
            ))
            && tick.get("t") == Some(&native_persistence::nbt::Tag::Int(4))));
        assert_eq!(
            native_persistence::nbt::read(&native_persistence::nbt::write(neighbor).unwrap())
                .unwrap(),
            *neighbor
        );
        let mut deferred = mixed.finish().unwrap();
        assert_eq!(
            deferred.deferred_chunks().collect::<Vec<_>>(),
            vec![distant]
        );
        // Entity source coverage is intentionally incomplete in this fixture;
        // even with all terrain chunks present, no region set may be staged.
        assert!(batch.converted_region_drafts(&deferred, 1).is_err());
        let deferred_checkpoint = batch
            .checkpoint_postprocessing_expansion(&deferred)
            .unwrap();
        // Even a new pass with the same visible blocks and tasks is a distinct
        // snapshot: its tick and block entity state cannot reuse this proof.
        let mut different = batch
            .resume_generated_postprocessing(&deferred)
            .unwrap()
            .finish()
            .unwrap();
        assert!(
            batch
                .rebase_postprocessing_after_expansion(&mut different, &deferred_checkpoint)
                .is_err()
        );
        let farther = ChunkPos { x: 80, z: 0 };
        batch.request_features(farther).unwrap();
        while batch
            .step(&mut data, &mut classify, &mut resolve)
            .unwrap()
            .is_some()
        {}
        batch
            .rebase_postprocessing_after_expansion(&mut deferred, &deferred_checkpoint)
            .unwrap();
        assert_eq!(
            deferred.deferred_postprocessing_data(distant).unwrap(),
            pending_marks
        );
        assert!(
            deferred
                .ticks()
                .chunk(distant)
                .unwrap()
                .blocks
                .pack(42)
                .iter()
                .any(|tick| tick.kind == "minecraft:stone"
                    && tick.position == tick_position
                    && tick.delay == 4)
        );
        let mut mixed = batch.resume_generated_postprocessing(&deferred).unwrap();
        mixed.request_converted_chunk(distant).unwrap();
        while !mixed.poll(distant, 256).unwrap() {}
        assert_eq!(mixed.finish().unwrap().deferred_chunks().count(), 0);
        assert!(batch.validate_postprocessing(&processed).is_err());
        batch
            .rebase_postprocessing_after_expansion(&mut processed, &checkpoint)
            .unwrap();
        batch.validate_postprocessing(&processed).unwrap();
        let reads = processed.read_chunks.clone();
        processed.read_chunks.insert(ChunkPos {
            x: i32::MAX,
            z: i32::MAX,
        });
        assert!(batch.validate_postprocessing(&processed).is_err());
        processed.read_chunks = reads;
        batch.validate_postprocessing(&processed).unwrap();
        assert_eq!(
            processed.world.block(8, 8, 8).unwrap().name,
            "minecraft:air"
        );
        assert_eq!(
            processed.source.block(8, 8, 8).unwrap().name,
            "minecraft:brown_mushroom"
        );
        assert!(processed.world.chunks.contains_key(&far));
        assert!(batch.postprocessed_light_snapshot(&processed).is_ok());
        let mut resumed = batch.resume_generated_postprocessing(&processed).unwrap();
        assert!(resumed.poll(center, 256).is_err());
        batch
            .register_generated_postprocessing_chunk(&mut resumed, distant)
            .unwrap();
        while !resumed.poll(distant, 256).unwrap() {}
        let extended = resumed.finish().unwrap();
        batch.validate_postprocessing(&extended).unwrap();
        assert!(extended.chunks.contains(&center));
        assert!(extended.chunks.contains(&distant));
        assert!(!processed.chunks.contains(&distant));
        assert_eq!(extended.world.block(8, 8, 8).unwrap().name, "minecraft:air");
        assert_eq!(extended.ticks().registration_order(), &[center, distant]);
        assert!(batch.request_spawn_without_mobs(center, false).is_err());
        let (schedule, _, terrain, light) = batch.into_parts().unwrap();
        assert_eq!(
            schedule.completed(center),
            Some(schedule::GenerationStage::Spawn)
        );
        let (FreshBatchLight::Staged(engine), registry) = light.unwrap() else {
            panic!("expected propagated light history")
        };
        assert_eq!(
            engine
                .snapshot(&terrain.unwrap(), [center], &registry)
                .unwrap()
                .block_light([8, 8, 8]),
            Some(1)
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_batch_runs_nested_template_feature_transactionally() -> Result<()> {
        use flate2::{Compression, write::GzEncoder};
        use native_persistence::nbt::{self, NamedTag, Tag, TagType};
        use native_resources::{
            carver::tags::CarverBlockTags, dimension_lighting::GeneratedDimensionLighting,
        };
        use native_world::loaded::{BlockState, ChunkPos};
        use std::io::Write;
        struct FeatureData {
            vanilla: native_resources::packs::ResourceStack,
            template: Vec<u8>,
        }
        impl ResourceProvider for FeatureData {
            fn read_asset(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                self.vanilla.read_asset(path)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path == "data/test/structure/template.nbt" {
                    return Ok(Some(self.template.clone()));
                }
                if path == "data/minecraft/worldgen/biome/plains.json" {
                    return Ok(Some(serde_json::to_vec(
                        &json!({"has_precipitation":true,"temperature":0.8,"carvers":[],"features":[[
                            {"feature":{"type":"minecraft:sequence","features":[{"feature":{"type":"minecraft:template","templates":[{"weight":1,"data":{"id":"test:template"}}]},"placement":[]}]},"placement":[{"type":"minecraft:offset","x":8,"y":8,"z":8}]}
                        ]]}),
                    )?));
                }
                if path.starts_with("data/minecraft/tags/") {
                    return self.vanilla.read_data(path);
                }
                if let Some(value) = Data.read_data(path)? {
                    return Ok(Some(value));
                }
                self.vanilla.read_data(path)
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                self.vanilla.list_data(folder)
            }
        }
        let list = |element_type, values| Tag::List {
            element_type,
            values,
        };
        for (name, supported) in [("minecraft:stone", true), ("minecraft:diamond_ore", false)] {
            let document = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    (
                        "size".into(),
                        list(TagType::Int, vec![Tag::Int(1), Tag::Int(1), Tag::Int(1)]),
                    ),
                    (
                        "palette".into(),
                        list(
                            TagType::Compound,
                            vec![Tag::Compound(vec![("id".into(), Tag::String(name.into()))])],
                        ),
                    ),
                    (
                        "blocks".into(),
                        list(
                            TagType::Compound,
                            vec![Tag::Compound(vec![
                                (
                                    "pos".into(),
                                    list(TagType::Int, vec![Tag::Int(0), Tag::Int(0), Tag::Int(0)]),
                                ),
                                ("state".into(), Tag::Int(0)),
                            ])],
                        ),
                    ),
                    ("entities".into(), list(TagType::Compound, vec![])),
                ]),
            };
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&nbt::write(&document)?)?;
            let game =
                native_resources::default_minecraft_dir().context("Minecraft directory missing")?;
            let mut vanilla = native_resources::packs::ResourceStack::open(&game)?;
            let registry = vanilla.vanilla_generated_block_registry()?;
            let blocks = vanilla.vanilla_block_ids()?;
            let mut data = FeatureData {
                vanilla,
                template: encoder.finish()?,
            };
            let tags = CarverBlockTags::load(&mut data, &blocks)?;
            let generator =
                TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)?;
            let mut batch =
                FreshTerrainBatch::new_without_structures(generator, tags, "minecraft:overworld")?;
            let lighting = GeneratedDimensionLighting {
                dimension: ResourceId::parse("minecraft:overworld")?,
                dimension_type: None,
                inline_dimension_type: None,
                min_y: 0,
                height: 16,
                has_skylight: true,
                ambient_light: Some(0.0),
            };
            batch.enable_decoration(&mut data, &BTreeSet::new(), blocks, &lighting)?;
            batch.enable_light_initialization(registry)?;
            let center = ChunkPos { x: 0, z: 0 };
            batch.request_features(center)?;
            loop {
                let before = batch.snapshot();
                let result = batch.step(
                    &mut data,
                    &mut |v| {
                        let id = v.as_str().context("state ID")?;
                        Ok(CarverBlockState {
                            is_air: id == "minecraft:air",
                            has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
                        })
                    },
                    &mut |v| {
                        Ok(BlockState {
                            name: v
                                .as_str()
                                .or_else(|| v.get("id").and_then(Value::as_str))
                                .context("state ID")?
                                .into(),
                            properties: BTreeMap::new(),
                        })
                    },
                );
                match result {
                    Ok(Some(_)) => {}
                    Ok(None) if supported => break,
                    Err(error) if !supported => {
                        ensure!(
                            format!("{error:#}")
                                .contains("unsupported portal template static shape"),
                            "unexpected error: {error:#}"
                        );
                        assert!(Arc::ptr_eq(
                            &before.context("missing terrain")?,
                            &batch.snapshot().context("missing terrain")?
                        ));
                        assert_ne!(
                            batch.schedule().completed(center),
                            Some(schedule::GenerationStage::Features)
                        );
                        break;
                    }
                    other => anyhow::bail!("unexpected template generation result {other:?}"),
                }
            }
            if supported {
                assert_eq!(
                    batch
                        .snapshot()
                        .context("missing terrain")?
                        .block(8, 8, 8)
                        .context("missing block")?
                        .name,
                    name
                );
            }
        }
        Ok(())
    }
    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn generated_ladder_drop_proves_inert_and_round_trips_world() -> Result<()> {
        use native_core::random::{LegacyRandom, XoroshiroRandom};
        use native_persistence::{
            nbt::{NamedTag, Tag, TagType},
            save::FreshWorldDraft,
            world::{DimensionId, SavedClock, TARGET_DATA_VERSION, WorldReader},
        };
        use native_resources::{
            carver::tags::CarverBlockTags, dimension_lighting::GeneratedDimensionLighting,
        };
        use native_world::loaded::{BlockState, ChunkPos};
        struct FixtureData(native_resources::packs::ResourceStack);
        impl ResourceProvider for FixtureData {
            fn read_asset(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                self.0.read_asset(path)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path.starts_with("data/minecraft/worldgen/biome/") {
                    return Ok(Some(br#"{"has_precipitation":true,"temperature":0.8,"carvers":[],"features":[]}"#.to_vec()));
                }
                self.0.read_data(path)
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                if folder == "worldgen/biome" {
                    Data.list_data(folder)
                } else {
                    self.0.list_data(folder)
                }
            }
        }
        let game =
            native_resources::default_minecraft_dir().context("Minecraft directory missing")?;
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let ids = resources.vanilla_block_ids()?;
        let mut data = FixtureData(resources);
        let tags = CarverBlockTags::load(&mut data, &ids)?;
        let mut settings = definition();
        settings["settings"]["disable_mob_generation"] = json!(true);
        let generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &settings, 42, 0, 16)?;
        let mut batch =
            FreshTerrainBatch::new_without_structures(generator, tags, "minecraft:overworld")?;
        batch.enable_decoration(
            &mut data,
            &BTreeSet::new(),
            ids,
            &GeneratedDimensionLighting {
                dimension: ResourceId::parse("minecraft:overworld")?,
                dimension_type: None,
                inline_dimension_type: None,
                min_y: 0,
                height: 16,
                has_skylight: true,
                ambient_light: Some(0.0),
            },
        )?;
        batch.enable_light_initialization(registry)?;
        let light: Vec<_> = (-2..=2)
            .flat_map(|x| (-2..=2).map(move |z| ChunkPos { x, z }))
            .collect();
        let converted: Vec<_> = (-1..=1)
            .flat_map(|x| (-1..=1).map(move |z| ChunkPos { x, z }))
            .collect();
        for &pos in &light {
            batch.request_features(pos)?;
        }
        let mut classify = |v: &Value| -> Result<CarverBlockState> {
            let id = v
                .as_str()
                .or_else(|| v.get("id").and_then(Value::as_str))
                .context("state ID")?;
            Ok(CarverBlockState {
                is_air: id == "minecraft:air",
                has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
            })
        };
        let mut resolve = |v: &Value| -> Result<BlockState> {
            Ok(BlockState {
                name: v
                    .as_str()
                    .or_else(|| v.get("id").and_then(Value::as_str))
                    .context("state ID")?
                    .into(),
                properties: BTreeMap::new(),
            })
        };
        while batch
            .step(&mut data, &mut classify, &mut resolve)?
            .is_some()
        {}
        let center = ChunkPos { x: 0, z: 0 };
        batch.inject_water_ladder_fixture(center)?;
        batch.request_light_initialization_many(light.iter().copied())?;
        while batch
            .step(&mut data, &mut classify, &mut resolve)?
            .is_some()
        {}
        batch.seal_for_light_propagation()?;
        for &pos in &converted {
            batch.request_light(pos)?;
        }
        while batch
            .step(&mut data, &mut classify, &mut resolve)?
            .is_some()
        {}
        let cow = Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:cow".into())),
            ("UUID".into(), Tag::IntArray(vec![21, 22, 23, 24])),
            (
                "Pos".into(),
                Tag::List {
                    element_type: TagType::Double,
                    values: vec![Tag::Double(1.5), Tag::Double(16.0), Tag::Double(1.5)],
                },
            ),
        ]);
        for &pos in &converted {
            if pos == center {
                batch.publish_completed_spawn(
                    pos,
                    &[GeneratedEntityAddition {
                        block_position: [1, 16, 1],
                        record: GeneratedEntityRecord::Saved(cow.clone()),
                    }],
                )?;
            } else {
                batch.request_spawn_without_mobs(pos, false)?;
            }
            while batch
                .step(&mut data, &mut classify, &mut resolve)?
                .is_some()
            {}
        }
        let mut stage = batch.begin_generated_postprocessing_with_neighbors(
            [center],
            converted.iter().copied(),
            0,
            0,
        )?;
        stage.set_water_source_conversion(false)?;
        stage.set_block_drops(postprocessing_drops::GeneratedBlockDrops::new(
            Arc::new(native_resources::loot::BlockLootTables::load(&mut data)?),
            42,
            native_persistence::random_sequences::RandomSequences::read(None)?,
            LegacyRandom::new(42),
            XoroshiroRandom::new(77),
            true,
        ))?;
        while !stage.poll(center, 256)? {}
        let processed = stage.finish()?;
        let drops = processed.block_drops().context("drop checkpoint missing")?;
        assert_eq!(drops.operations(), 1);
        assert_eq!(drops.destroy_events().len(), 1);
        let block_entities = &drops.destroy_events()[0].block_entities()[&center];
        assert_eq!(block_entities.len(), 1);
        assert!(
            matches!(block_entities[0].get("id"), Some(Tag::String(id)) if id.matches("minecraft:chest"))
        );
        assert_eq!(drops.records(center).len(), 1);
        assert!(drops.random_sequences().is_dirty());
        let proof = batch.certify_inert_destroy_events(&processed)?;
        assert!(batch.converted_region_drafts(&processed, 1).is_err());
        let regions = batch.converted_region_drafts_with_inert_events(&processed, 1, &proof)?;
        let directory = tempfile::tempdir()?;
        let uuid = [1, -2, 3, 4];
        let dimension = DimensionId::parse("minecraft:overworld")?;
        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    ("Time".into(), Tag::Long(0)),
                    ("singleplayer_uuid".into(), Tag::IntArray(uuid.to_vec())),
                    (
                        "spawn".into(),
                        Tag::Compound(vec![
                            (
                                "dimension".into(),
                                Tag::String("minecraft:overworld".into()),
                            ),
                            ("pos".into(), Tag::IntArray(vec![0, 8, 0])),
                            ("yaw".into(), Tag::Float(0.0)),
                            ("pitch".into(), Tag::Float(0.0)),
                        ]),
                    ),
                ]),
            )]),
        };
        let worldgen = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![
                        ("seed".into(), Tag::Long(42)),
                        (
                            "dimensions".into(),
                            Tag::Compound(vec![(
                                "minecraft:overworld".into(),
                                Tag::Compound(vec![
                                    ("type".into(), Tag::String("minecraft:overworld".into())),
                                    (
                                        "generator".into(),
                                        Tag::Compound(vec![(
                                            "type".into(),
                                            Tag::String("minecraft:noise".into()),
                                        )]),
                                    ),
                                ]),
                            )]),
                        ),
                    ]),
                ),
            ]),
        };
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
                (
                    "Dimension".into(),
                    Tag::String("minecraft:overworld".into()),
                ),
                (
                    "Pos".into(),
                    Tag::List {
                        element_type: TagType::Double,
                        values: vec![Tag::Double(0.5), Tag::Double(8.0), Tag::Double(0.5)],
                    },
                ),
            ]),
        };
        let mut draft = FreshWorldDraft::new(
            level,
            worldgen,
            player,
            uuid,
            42,
            BTreeMap::from([(dimension.clone(), SavedClock::default())]),
        )?;
        draft.set_random_sequences(drops.random_sequences())?;
        for (_, region) in regions {
            draft.add_region(dimension.clone(), region)?;
        }
        let stage = draft.stage(directory.path())?;
        let mut reader = WorldReader::open(stage.path(), dimension)?;
        assert_eq!(
            reader.random_sequences()?.source(),
            Some(&drops.random_sequences().draft()?)
        );
        let entities = reader
            .read_entity_chunk(0, 0)?
            .context("entity chunk missing")?;
        assert_eq!(entities.entities().len(), 2);
        assert_eq!(&entities.entities()[0], &cow);
        assert_eq!(&entities.entities()[1..], drops.records(center));
        let terrain = reader.read_chunk(0, 0)?.context("terrain chunk missing")?;
        let Some(Tag::List { values, .. }) = terrain.document.value.get("block_entities") else {
            anyhow::bail!("saved chest is missing")
        };
        let mut expected_chest = block_entities[0].clone();
        let Tag::Compound(fields) = &mut expected_chest else {
            unreachable!()
        };
        fields.push(("keepPacked".into(), Tag::Byte(0)));
        assert_eq!(values, &[expected_chest]);
        Ok(())
    }

    #[test]
    fn fresh_batch_executes_features_with_initial_light_and_rolls_back_failures() {
        use native_resources::{
            carver::tags::CarverBlockTags, dimension_lighting::GeneratedDimensionLighting,
        };
        use native_world::loaded::{BlockState, ChunkPos};
        struct FeatureData {
            unsupported: bool,
        }
        impl ResourceProvider for FeatureData {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path == "data/minecraft/worldgen/biome/plains.json" {
                    let kind = if self.unsupported {
                        "example:unsupported"
                    } else {
                        "minecraft:simple_block"
                    };
                    return Ok(Some(serde_json::to_vec(
                        &json!({"has_precipitation":true,"temperature":0.8,"carvers":[],"features":[[
                            {"feature":{"type":kind,"to_place":{"id":"minecraft:melon"}},"placement":[{"type":"minecraft:offset","x":8,"y":8,"z":8}]},
                            {"feature":{"type":"minecraft:simple_block","to_place":{"id":"minecraft:red_mushroom"}},"placement":[{"type":"minecraft:offset","x":9,"y":8,"z":8}]}
                        ]]}),
                    )?));
                }
                if path == "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                    || path == "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json"
                {
                    return Ok(Some(
                        br#"{"values":["minecraft:stone","minecraft:dirt","minecraft:melon"]}"#
                            .to_vec(),
                    ));
                }
                if path == "data/minecraft/tags/block/overrides_mushroom_light_requirement.json" {
                    return Ok(Some(br#"{"values":[]}"#.to_vec()));
                }
                Data.read_data(path)
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                Data.list_data(folder)
            }
        }
        let registry: BTreeSet<_> = [
            "air",
            "cave_air",
            "void_air",
            "bedrock",
            "stone",
            "dirt",
            "water",
            "lava",
            "melon",
            "red_mushroom",
        ]
        .into_iter()
        .map(|s| format!("minecraft:{s}"))
        .collect();
        let center = ChunkPos { x: 0, z: 0 };
        for (has_sky, unsupported) in [(true, false), (false, false), (false, true)] {
            let mut data = FeatureData { unsupported };
            let tags = CarverBlockTags::load(&mut data, &registry).unwrap();
            let generator =
                TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)
                    .unwrap();
            let mut batch =
                FreshTerrainBatch::new_without_structures(generator, tags, "minecraft:overworld")
                    .unwrap();
            assert!(batch.request_features(center).is_err());
            assert!(batch.spawn_heightmaps(center).is_err());
            let lighting = GeneratedDimensionLighting {
                dimension: ResourceId::parse("minecraft:overworld").unwrap(),
                dimension_type: Some(ResourceId::parse("example:custom_type").unwrap()),
                inline_dimension_type: None,
                min_y: 0,
                height: 16,
                has_skylight: has_sky,
                ambient_light: Some(0.0),
            };
            let mut invalid = lighting.clone();
            invalid.height = 32;
            assert!(
                batch
                    .enable_decoration(&mut data, &BTreeSet::new(), registry.clone(), &invalid)
                    .is_err()
            );
            batch
                .enable_decoration(&mut data, &BTreeSet::new(), registry.clone(), &lighting)
                .unwrap();
            batch.request_features(center).unwrap();
            let mut classify = |v: &Value| -> Result<CarverBlockState> {
                let name = v
                    .as_str()
                    .or_else(|| v.get("id").and_then(Value::as_str))
                    .context("state ID")?;
                Ok(CarverBlockState {
                    is_air: name == "minecraft:air",
                    has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                })
            };
            let mut resolve = |v: &Value| -> Result<BlockState> {
                Ok(BlockState {
                    name: v
                        .as_str()
                        .or_else(|| v.get("id").and_then(Value::as_str))
                        .context("state ID")?
                        .into(),
                    properties: BTreeMap::new(),
                })
            };
            let mut before_feature = None;
            loop {
                if batch
                    .schedule()
                    .next_ready()
                    .is_some_and(|(_, stage)| stage == schedule::GenerationStage::Features)
                {
                    before_feature = batch.snapshot();
                }
                match batch.step(&mut data, &mut classify, &mut resolve) {
                    Ok(Some(_)) => {}
                    Ok(None) if !unsupported => break,
                    Err(_) if unsupported => break,
                    other => panic!("unexpected batch result {other:?}"),
                }
            }
            let before = before_feature.unwrap();
            assert_eq!(
                before.dimension_type.as_deref(),
                Some("example:custom_type")
            );
            assert_eq!(before.chunks.len(), 9);
            assert_eq!(before.block(8, 8, 8).unwrap().name, "minecraft:dirt");
            if unsupported {
                assert!(Arc::ptr_eq(&before, &batch.snapshot().unwrap()));
                assert_eq!(
                    batch.schedule().completed(center),
                    Some(schedule::GenerationStage::Terrain)
                );
                assert!(!batch.is_complete());
                continue;
            }
            assert!(batch.is_complete());
            assert_eq!(
                batch.schedule().completed(center),
                Some(schedule::GenerationStage::Features)
            );
            let maps = batch
                .spawn_heightmaps(center)
                .unwrap()
                .expect("primed generation heightmaps");
            use native_persistence::heightmap::SpawnHeightmapKind;
            for z in 0..16 {
                for x in 0..16 {
                    assert_eq!(
                        maps.highest(SpawnHeightmapKind::WorldSurface, x, z),
                        Some(15)
                    );
                    assert_eq!(maps.highest(SpawnHeightmapKind::OceanFloor, x, z), Some(15));
                    assert_eq!(
                        maps.highest(SpawnHeightmapKind::MotionBlocking, x, z),
                        Some(15)
                    );
                }
            }
            let after = batch.snapshot().unwrap();
            assert_eq!(after.block(8, 8, 8).unwrap().name, "minecraft:melon");
            assert_eq!(
                after.block(9, 8, 8).unwrap().name,
                if has_sky {
                    "minecraft:dirt"
                } else {
                    "minecraft:red_mushroom"
                }
            );
            assert_eq!(before.block(8, 8, 8).unwrap().name, "minecraft:dirt");
        }
    }
    #[test]
    fn fresh_terrain_batch_runs_dependencies_and_stops_after_failure() {
        use native_resources::carver::tags::CarverBlockTags;
        use native_world::loaded::{BlockState, ChunkPos};
        let mut data = Data;
        let registry: BTreeSet<_> = ["air", "bedrock", "stone", "dirt", "water", "lava"]
            .into_iter()
            .map(|s| format!("minecraft:{s}"))
            .collect();
        let make_batch = |data: &mut Data| {
            let tags = CarverBlockTags::load(data, &registry).unwrap();
            let generator =
                TerrainGenerator::without_terrain_adjustments(data, &definition(), 42, 0, 16)
                    .unwrap();
            FreshTerrainBatch::new_without_structures(generator, tags, "minecraft:overworld")
                .unwrap()
        };
        let mut classify = |v: &Value| -> Result<CarverBlockState> {
            let name = v.as_str().context("expected fixture state")?;
            Ok(CarverBlockState {
                is_air: name == "minecraft:air",
                has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
            })
        };
        let mut resolve = |v: &Value| -> Result<BlockState> {
            Ok(BlockState {
                name: v.as_str().context("expected fixture state")?.into(),
                properties: BTreeMap::new(),
            })
        };
        let center = ChunkPos { x: 0, z: 0 };
        let east = ChunkPos { x: 1, z: 0 };
        let mut batch = make_batch(&mut data);
        assert!(batch.is_complete());
        assert!(batch.request(ChunkPos { x: i32::MAX, z: 0 }).is_err());
        assert!(batch.is_complete());
        batch.request(center).unwrap();
        batch.request(east).unwrap();
        let mut first_snapshot = None;
        let mut terrain_steps = Vec::new();
        while let Some((pos, stage)) = batch.step(&mut data, &mut classify, &mut resolve).unwrap() {
            if stage == schedule::GenerationStage::Terrain {
                terrain_steps.push(pos);
                if first_snapshot.is_none() {
                    first_snapshot = batch.snapshot();
                }
            }
        }
        assert!(batch.is_complete());
        assert_eq!(terrain_steps.len(), 2);
        let first = first_snapshot.unwrap();
        assert_eq!(first.chunks.len(), 1);
        let (schedule, biomes, world, light) = batch.into_parts().unwrap();
        assert!(light.is_none());
        assert_eq!(
            schedule.completed(center),
            Some(schedule::GenerationStage::Terrain)
        );
        assert_eq!(
            schedule.completed(east),
            Some(schedule::GenerationStage::Terrain)
        );
        assert!(biomes.chunk([0, 0]).is_some() && biomes.chunk([1, 0]).is_some());
        let snapshot = world.unwrap().snapshot();
        assert_eq!(snapshot.chunks.len(), 2);
        assert_eq!(snapshot.block(0, 0, 0).unwrap().name, "minecraft:dirt");
        assert_eq!(snapshot.block(16, 0, 0).unwrap().name, "minecraft:dirt");
        assert_eq!(first.chunks.len(), 1);
        let mut failing = make_batch(&mut data);
        failing.request(center).unwrap();
        let mut reject = |_: &Value| -> Result<BlockState> { anyhow::bail!("unsupported block") };
        loop {
            match failing.step(&mut data, &mut classify, &mut reject) {
                Ok(Some(_)) => {}
                Err(error) => {
                    assert!(error.to_string().contains("Terrain"));
                    break;
                }
                Ok(None) => panic!("terrain should have failed"),
            }
        }
        assert_eq!(
            failing.schedule().completed(center),
            Some(schedule::GenerationStage::Biomes)
        );
        assert!(failing.snapshot().is_none());
        assert!(!failing.is_complete());
        assert!(
            failing
                .step(&mut data, &mut classify, &mut resolve)
                .is_err()
        );
        assert!(failing.request(east).is_err());
        assert!(failing.into_parts().is_err());
    }
    #[test]
    fn schedule_runs_biomes_and_carved_terrain_transactionally() {
        use native_resources::carver::tags::CarverBlockTags;
        use native_world::loaded::{BlockState, ChunkPos};
        use schedule::{GenerationSchedule, GenerationStage};
        let mut data = Data;
        let mut generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)
                .unwrap();
        let mut evaluator = DensityEvaluator::default();
        let mut neighborhood = generator.biome_neighborhood().unwrap();
        let mut plan = GenerationSchedule::new();
        let center = ChunkPos { x: 0, z: 0 };
        plan.request(center, GenerationStage::Terrain).unwrap();
        assert!(
            plan.run_biomes(&mut generator, &mut evaluator, &mut neighborhood, center)
                .is_err()
        );
        while !plan.ready(center, GenerationStage::Terrain) {
            let (pos, stage) = plan.next_ready().unwrap();
            match stage {
                GenerationStage::Biomes => plan
                    .run_biomes(&mut generator, &mut evaluator, &mut neighborhood, pos)
                    .unwrap(),
                // This test has no structure generation enabled.
                GenerationStage::StructureStarts | GenerationStage::StructureReferences => {
                    plan.complete(pos, stage).unwrap()
                }
                _ => panic!("unexpected stage {stage:?}"),
            }
        }
        assert!(neighborhood.chunk([0, 0]).is_some());
        assert!(
            plan.run_biomes(&mut generator, &mut evaluator, &mut neighborhood, center)
                .is_err()
        );
        let registry: BTreeSet<_> = ["air", "bedrock", "stone", "dirt", "water", "lava"]
            .into_iter()
            .map(|s| format!("minecraft:{s}"))
            .collect();
        let tags = CarverBlockTags::load(&mut data, &registry).unwrap();
        let mut cache = CarverCache::default();
        let mut assembled = None;
        let classify = |v: &Value| -> Result<CarverBlockState> {
            let name = v.as_str().context("expected simple fixture state")?;
            Ok(CarverBlockState {
                is_air: name == "minecraft:air",
                has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
            })
        };
        let resolve = |v: &Value| -> Result<BlockState> {
            Ok(BlockState {
                name: v.as_str().context("expected simple fixture state")?.into(),
                properties: BTreeMap::new(),
            })
        };
        assert!(
            plan.run_terrain(
                &mut generator,
                &mut data,
                &mut evaluator,
                &mut cache,
                &neighborhood,
                &tags,
                &mut assembled,
                center,
                "minecraft:overworld",
                true,
                classify,
                resolve
            )
            .is_err()
        );
        assert_eq!(plan.completed(center), Some(GenerationStage::Biomes));
        assert!(
            plan.run_terrain(
                &mut generator,
                &mut data,
                &mut evaluator,
                &mut cache,
                &neighborhood,
                &tags,
                &mut assembled,
                center,
                "minecraft:overworld",
                false,
                classify,
                |_| anyhow::bail!("unsupported fixture state")
            )
            .is_err()
        );
        assert_eq!(plan.completed(center), Some(GenerationStage::Biomes));
        assert!(assembled.is_none());
        // Retry with a new generator and caches after a failed generation.
        let mut generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)
                .unwrap();
        let mut evaluator = DensityEvaluator::default();
        let mut cache = CarverCache::default();
        plan.run_terrain(
            &mut generator,
            &mut data,
            &mut evaluator,
            &mut cache,
            &neighborhood,
            &tags,
            &mut assembled,
            center,
            "minecraft:overworld",
            false,
            classify,
            resolve,
        )
        .unwrap();
        let terrain = assembled.as_ref().unwrap().snapshot();
        assert_eq!(plan.completed(center), Some(GenerationStage::Terrain));
        assert_eq!(
            terrain.chunks[&center].status.as_deref(),
            Some("minecraft:terrain")
        );
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    assert_eq!(terrain.block(x, y, z).unwrap().name, "minecraft:dirt");
                }
            }
        }
        let east = ChunkPos { x: 1, z: 0 };
        plan.request(east, GenerationStage::Terrain).unwrap();
        while !plan.ready(east, GenerationStage::Terrain) {
            let (pos, stage) = plan.next_ready().unwrap();
            match stage {
                GenerationStage::Biomes => plan
                    .run_biomes(&mut generator, &mut evaluator, &mut neighborhood, pos)
                    .unwrap(),
                GenerationStage::StructureStarts | GenerationStage::StructureReferences => {
                    plan.complete(pos, stage).unwrap()
                }
                _ => panic!("unexpected stage {stage:?}"),
            }
        }
        assert!(
            plan.run_terrain(
                &mut generator,
                &mut data,
                &mut evaluator,
                &mut cache,
                &neighborhood,
                &tags,
                &mut assembled,
                east,
                "minecraft:the_nether",
                false,
                classify,
                resolve
            )
            .is_err()
        );
        assert_eq!(plan.completed(east), Some(GenerationStage::Biomes));
        assert!(Arc::ptr_eq(
            &terrain,
            &assembled.as_ref().unwrap().snapshot()
        ));
        let mut generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)
                .unwrap();
        let mut evaluator = DensityEvaluator::default();
        let mut cache = CarverCache::default();
        plan.run_terrain(
            &mut generator,
            &mut data,
            &mut evaluator,
            &mut cache,
            &neighborhood,
            &tags,
            &mut assembled,
            east,
            "minecraft:overworld",
            false,
            classify,
            resolve,
        )
        .unwrap();
        assert_eq!(plan.completed(east), Some(GenerationStage::Terrain));
        assert!(!terrain.chunks.contains_key(&east));
        assert!(
            assembled
                .as_ref()
                .unwrap()
                .snapshot()
                .chunks
                .contains_key(&east)
        );
    }
    #[test]
    fn generator_compiles_feature_schedule_from_its_biome_source() {
        use native_resources::feature_order::FeatureKey;
        struct BiomeData;
        impl ResourceProvider for BiomeData {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok((path == "data/minecraft/worldgen/biome/plains.json").then(|| br#"{"features":[["minecraft:ore_iron","minecraft:ore_gold"],[],["minecraft:ore_diamond"]]}"#.to_vec()))
            }
        }
        let generator =
            TerrainGenerator::without_terrain_adjustments(&mut Data, &definition(), 42, 0, 16)
                .unwrap();
        let ids: Vec<_> = ["ore_iron", "ore_gold", "ore_diamond"]
            .into_iter()
            .map(|s| ResourceId::parse(s).unwrap())
            .collect();
        let registry = ids.iter().cloned().collect();
        let schedule = generator
            .feature_schedule(&mut BiomeData, &registry)
            .unwrap();
        assert_eq!(
            schedule.steps(),
            vec![
                vec![
                    FeatureKey::Registered(ids[0].clone()),
                    FeatureKey::Registered(ids[1].clone())
                ],
                vec![],
                vec![FeatureKey::Registered(ids[2].clone())]
            ]
        );
    }

    struct PlanningData;
    impl ResourceProvider for PlanningData {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            let features = match path {
                "data/minecraft/worldgen/biome/plains.json" => Some(json!([
                    ["test:f0", "test:f2"],
                    ["test:f3"],
                    [],
                    ["test:f6"]
                ])),
                "data/minecraft/worldgen/biome/desert.json" => {
                    Some(json!([["test:f1", "test:f2"], [], ["test:f4"]]))
                }
                "data/minecraft/worldgen/biome/forest.json" => {
                    Some(json!([["test:f1", "test:f2"], ["test:f5"]]))
                }
                _ => None,
            };
            match features {
                Some(features) => Ok(Some(serde_json::to_vec(&json!({"features":features}))?)),
                None => Data.read_data(path),
            }
        }
        fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
            ensure!(folder == "worldgen/biome", "unexpected registry");
            ["plains", "desert", "forest"]
                .into_iter()
                .map(ResourceId::parse)
                .collect()
        }
    }
    fn planning_definition() -> Value {
        let mut value = definition();
        let parameters = json!({"temperature":0,"humidity":0,"continentalness":0,"erosion":0,"depth":0,"weirdness":0,"offset":0});
        value["biome_source"] = json!({"type":"minecraft:multi_noise","biomes":[
            {"biome":"minecraft:plains","parameters":parameters},
            {"biome":"minecraft:desert","parameters":parameters},
            {"biome":"minecraft:forest","parameters":parameters}
        ]});
        value
    }
    fn planning_neighborhood(
        generator: &TerrainGenerator,
        target: [i32; 2],
        mask: u32,
    ) -> BiomeNeighborhood {
        let mut result = generator.biome_neighborhood().unwrap();
        for dz in -1..=1 {
            for dx in -1..=1 {
                let chunk = [target[0] + dx, target[1] + dz];
                let mut values = vec![ResourceId::parse("example:other").unwrap(); 128];
                let candidate = match (dx, dz) {
                    (-1, -1) => Some((1, "plains")),
                    (1, 1) => Some((2, "desert")),
                    (-1, 1) => Some((4, "forest")),
                    _ => None,
                };
                if let Some((bit, biome)) = candidate {
                    if mask & bit != 0 {
                        values[127] = ResourceId::parse(biome).unwrap();
                    }
                }
                result
                    .insert(Arc::new(
                        QuartBiomeChunk::from_values(chunk, generator.seed, -16, 32, values)
                            .unwrap(),
                    ))
                    .unwrap();
            }
        }
        result
    }

    #[test]
    fn decoration_actions_keep_structure_and_feature_step_order() {
        use DecorationAction::{Feature, Structure};
        assert_eq!(
            ordered_decoration_actions(
                &[(0, 2), (3, 0), (3, 5), (7, 1)],
                &[(0, 0), (2, 3), (3, 0), (3, 4), (11, 0)]
            )
            .unwrap(),
            vec![
                Structure(0),
                Feature(0),
                Feature(1),
                Structure(1),
                Structure(2),
                Feature(2),
                Feature(3),
                Structure(3),
                Feature(4)
            ]
        );
        assert_eq!(ordered_decoration_actions(&[], &[]).unwrap(), vec![]);
        assert!(ordered_decoration_actions(&[(2, 1), (2, 1)], &[]).is_err());
        assert!(ordered_decoration_actions(&[(3, 0), (2, 1)], &[]).is_err());
        assert!(ordered_decoration_actions(&[], &[(0, -1)]).is_err());
    }

    #[test]
    fn decoration_plan_checks_neighborhood_and_source() {
        let generator = TerrainGenerator::without_terrain_adjustments(
            &mut PlanningData,
            &planning_definition(),
            42,
            -16,
            32,
        )
        .unwrap();
        let registry = (0..7)
            .map(|i| ResourceId::parse(&format!("test:f{i}")).unwrap())
            .collect();
        let schedule = generator
            .feature_schedule(&mut PlanningData, &registry)
            .unwrap();
        let mut neighborhood = planning_neighborhood(&generator, [-2, 3], 3);
        let plan = generator
            .decoration_plan(&schedule, &neighborhood, [-2, 3])
            .unwrap();
        assert_eq!(plan.origin, [-32, -16, 48]);
        let entry = native_resources::structure_decoration::StructureDecorationEntry {
            id: ResourceId::parse("test:structure").unwrap(),
            step: 0,
            index: 5,
        };
        let start = SimpleStructureStart {
            kind: native_resources::structure_start::SimpleStructureKind::BuriedTreasure,
            chunk: [-2, 3],
            generation_point: [-24, 0, 56],
            orientation: None,
            bounds: native_core::beardifier::BoundingBox::new([-23, 0, 57], [-23, 0, 57]).unwrap(),
            terrain_adjustment: native_core::beardifier::TerrainAdjustment::None,
        };
        let structure = structure_batch::PlannedStructureDecoration {
            entry: &entry,
            starts: vec![&start],
        };
        let actions = plan.actions_with_structures(&[structure]).unwrap();
        let mixed = [structure_batch::PlannedMixedStructureDecoration {
            entry: &entry,
            starts: vec![structure_batch::PlannedStructureStart::Simple(&start)],
        }];
        assert_eq!(plan.actions_with_mixed_structures(&mixed).unwrap(), actions);
        assert_eq!(actions.first(), Some(&DecorationAction::Structure(0)));
        assert_eq!(
            actions
                .iter()
                .filter(|action| matches!(action, DecorationAction::Feature(_)))
                .count(),
            plan.features.len()
        );
        let names: Vec<_> = plan.features.iter().map(|f| f.feature).collect();
        assert!(
            !names.contains(&&native_resources::feature_order::FeatureKey::Registered(
                ResourceId::parse("test:f5").unwrap()
            ))
        );
        assert!(
            names.contains(&&native_resources::feature_order::FeatureKey::Registered(
                ResourceId::parse("test:f4").unwrap()
            ))
        );
        neighborhood.chunks.remove(&[-3, 2]);
        assert!(
            generator
                .decoration_plan(&schedule, &neighborhood, [-2, 3])
                .is_err()
        );
        let wrong = FeatureSchedule::load(
            &mut PlanningData,
            &[
                ResourceId::parse("desert").unwrap(),
                ResourceId::parse("plains").unwrap(),
                ResourceId::parse("forest").unwrap(),
            ],
            &registry,
        )
        .unwrap();
        assert!(
            generator
                .decoration_plan(
                    &wrong,
                    &planning_neighborhood(&generator, [-2, 3], 3),
                    [-2, 3]
                )
                .is_err()
        );
    }

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
    fn decoration_selection_and_randomness_match_java() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(||std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(||PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        assert_eq!(manifest["id"], "26.3");
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for lib in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let source = temp.path().join("DecorationPlanOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/DecorationPlanOracle.java"),
        )
        .unwrap();
        let run = |cmd: &mut Command| {
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "Java decoration oracle failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg(&source));
        let registry = (0..7)
            .map(|i| ResourceId::parse(&format!("test:f{i}")).unwrap())
            .collect();
        let mut cases = Vec::new();
        let mut rust = Vec::new();
        for seed in [0i64, 1, -1, i64::MIN] {
            for mask in 0..8u32 {
                let target = [mask as i32 - 4, 3 - mask as i32];
                let mut present = vec![3, 3];
                for bit in 0..3 {
                    if mask & (1 << bit) != 0 {
                        present.push(bit);
                    }
                }
                cases.push(json!({"seed":seed,"x":target[0],"z":target[1],"present":present}));
                let generator = TerrainGenerator::without_terrain_adjustments(
                    &mut PlanningData,
                    &planning_definition(),
                    seed,
                    -16,
                    32,
                )
                .unwrap();
                let schedule = generator
                    .feature_schedule(&mut PlanningData, &registry)
                    .unwrap();
                let neighborhood = planning_neighborhood(&generator, target, mask);
                let plan = generator
                    .decoration_plan(&schedule, &neighborhood, target)
                    .unwrap();
                assert_eq!(plan.origin, [target[0] * 16, -16, target[1] * 16]);
                let mut features = Vec::new();
                for feature in &plan.features {
                    let native_resources::feature_order::FeatureKey::Registered(id) =
                        feature.feature
                    else {
                        panic!("unexpected inline feature")
                    };
                    let id: i32 = id.path.strip_prefix('f').unwrap().parse().unwrap();
                    let mut random = plan.feature_random(feature);
                    features.push(json!([feature.step, feature.index, id, random.next_long()]));
                }
                rust.push(json!({"deco":plan.decoration_seed,"features":features}));
            }
        }
        let input = temp.path().join("decoration.json");
        std::fs::write(
            &input,
            serde_json::to_vec(
                &json!({"biomes":[[[0,2],[3],[],[6]],[[1,2],[],[4]],[[1,2],[5]]],"cases":cases}),
            )
            .unwrap(),
        )
        .unwrap();
        let output = run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg("DecorationPlanOracle")
            .arg(input));
        let expected: Vec<Value> = serde_json::from_str(output.lines().last().unwrap()).unwrap();
        assert_eq!(rust, expected);
        assert_eq!(rust.len(), 32);
    }
    #[test]
    fn noise_biome_lookup_does_not_apply_seeded_block_zoom() {
        let mut neighbors = BiomeNeighborhood::new(42, 0, 16).unwrap();
        for z in -1..=1 {
            for x in -1..=1 {
                let id = ResourceId::parse(&format!("example:biome_{}_{}", x + 1, z + 1)).unwrap();
                neighbors
                    .insert(Arc::new(
                        QuartBiomeChunk::from_values([x, z], 42, 0, 16, vec![id; 64]).unwrap(),
                    ))
                    .unwrap();
            }
        }
        let mut different = false;
        for z in -8_i32..=8 {
            for x in -8_i32..=8 {
                let noise = neighbors.noise_biome_at_block(x, 1000, z).unwrap();
                assert_eq!(
                    noise.path,
                    format!("biome_{}_{}", x.div_euclid(16) + 1, z.div_euclid(16) + 1)
                );
                if noise != neighbors.biome_at_block(x, 15, z).unwrap() {
                    different = true;
                }
            }
        }
        assert!(different, "fixture must cross a zoomed biome boundary");
    }

    #[test]
    fn cloned_biome_neighborhood_shares_existing_chunks_but_not_new_entries() {
        let biome = ResourceId::parse("minecraft:plains").unwrap();
        let first = Arc::new(
            QuartBiomeChunk::from_values([0, 0], 42, 0, 16, vec![biome.clone(); 64]).unwrap(),
        );
        let mut original = BiomeNeighborhood::new(42, 0, 16).unwrap();
        original.insert(Arc::clone(&first)).unwrap();
        let mut expanded = original.clone();
        assert!(Arc::ptr_eq(expanded.chunk([0, 0]).unwrap(), &first));
        expanded
            .insert(Arc::new(
                QuartBiomeChunk::from_values([1, 0], 42, 0, 16, vec![biome; 64]).unwrap(),
            ))
            .unwrap();
        assert!(expanded.chunk([1, 0]).is_some());
        assert!(original.chunk([1, 0]).is_none());
        assert!(Arc::ptr_eq(original.chunk([0, 0]).unwrap(), &first));
    }

    #[test]
    fn biome_palette_preserves_indices_and_expands_only_on_request() {
        let plains = ResourceId::parse("minecraft:plains").unwrap();
        let forest = ResourceId::parse("minecraft:forest").unwrap();
        let input: Vec<_> = (0..1536)
            .map(|i| {
                if i % 7 == 0 {
                    forest.clone()
                } else {
                    plains.clone()
                }
            })
            .collect();
        let chunk = QuartBiomeChunk::from_values([-2, 3], 42, -64, 384, input.clone()).unwrap();
        assert_eq!(chunk.palette.len(), 2);
        assert_eq!(chunk.indices.len(), input.len());
        assert!(chunk.expanded.get().is_none());
        for z in 0..4 {
            for x in 0..4 {
                for y in 0..96 {
                    let index = (z * 4 + x) * 96 + y;
                    assert_eq!(
                        chunk.at(IVec3::new(-8 + x as i32, -16 + y as i32, 12 + z as i32)),
                        Some(&input[index])
                    );
                }
            }
        }
        assert!(chunk.expanded.get().is_none());
        assert_eq!(chunk.values(), input);
        assert!(chunk.expanded.get().is_some());
        assert!(
            QuartBiomeChunk::from_palette([0, 0], 0, 0, 16, vec![plains], vec![1; 64]).is_err()
        );
    }

    #[test]
    fn saved_biomes_preserve_section_order_and_reject_incomplete_inputs() {
        use native_persistence::{
            nbt::{JavaString, NamedTag, Tag},
            palette::{BiomePalette, ChunkSection},
            world::{ChunkPos as SavedPos, LoadedChunk, TARGET_DATA_VERSION},
        };
        let section = |y: i8| ChunkSection {
            y,
            blocks: None,
            biomes: Some(BiomePalette {
                names: vec![
                    "minecraft:plains".into(),
                    "minecraft:forest".into(),
                    "example:custom".into(),
                ],
                indices: (0..64)
                    .map(|i| ((i * 7 + usize::from(y == 0)) % 3) as u32)
                    .collect(),
            }),
            block_light: None,
            sky_light: None,
        };
        let mut saved = LoadedChunk {
            position: SavedPos { x: -2, z: 3 },
            data_version: TARGET_DATA_VERSION,
            status: Some("minecraft:full".into()),
            document: Arc::new(NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![]),
            }),
            sections: vec![section(0), section(-1)],
        };
        let mut checked = BTreeSet::new();
        let restored = QuartBiomeChunk::from_saved_chunk(&saved, 42, -16, 32, |id| {
            assert!(
                checked.insert(id.clone()),
                "each biome should be validated once"
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(checked.len(), 3);
        assert!(restored.expanded.get().is_none());
        for z in 0..4 {
            for x in 0..4 {
                for y in 0..8 {
                    let expected = saved.biome(-32 + x * 4, -16 + y * 4, 48 + z * 4).unwrap();
                    let actual = restored.at(IVec3::new(-8 + x, -4 + y, 12 + z)).unwrap();
                    assert_eq!(
                        format!("{}:{}", actual.namespace, actual.path),
                        String::from_utf16(&expected.0).unwrap()
                    );
                }
            }
        }
        assert!(restored.expanded.get().is_none());
        assert!(
            QuartBiomeChunk::from_saved_chunk(&saved, 42, -16, 32, |id| {
                ensure!(id.namespace != "example", "unknown biome");
                Ok(())
            })
            .is_err()
        );
        saved.status = Some("minecraft:structure_references".into());
        assert!(QuartBiomeChunk::from_saved_chunk(&saved, 42, -16, 32, |_| Ok(())).is_err());
        saved.status = Some(JavaString(vec![0xd800]));
        assert!(QuartBiomeChunk::from_saved_chunk(&saved, 42, -16, 32, |_| Ok(())).is_err());
        saved.status = Some("minecraft:biomes".into());
        saved.sections[0].biomes.as_mut().unwrap().indices[0] = 99;
        assert!(QuartBiomeChunk::from_saved_chunk(&saved, 42, -16, 32, |_| Ok(())).is_err());
        saved.sections[0] = section(0);
        saved.sections.pop();
        assert!(QuartBiomeChunk::from_saved_chunk(&saved, 42, -16, 32, |_| Ok(())).is_err());
        assert!(QuartBiomeChunk::from_saved_chunk(&saved, 42, 0, 4096 * 16, |_| Ok(())).is_err());
    }

    #[test]
    fn generates_biomes_and_surface_only_with_complete_matching_neighbors() {
        let mut data = Data;
        assert!(
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, -16, 16)
                .is_err()
        );
        let mut generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)
                .unwrap();
        let mut evaluator = DensityEvaluator::default();
        let mut neighbors = generator.biome_neighborhood().unwrap();
        let classify = |v: &Value| -> Result<SurfaceBlockKind> {
            Ok(match v.as_str().unwrap() {
                "minecraft:air" => SurfaceBlockKind::Air,
                "minecraft:water" | "minecraft:lava" => SurfaceBlockKind::Fluid,
                _ => SurfaceBlockKind::Solid,
            })
        };
        assert!(
            generator
                .generate_surface(&mut data, &mut evaluator, [0, 0], &neighbors, classify)
                .is_err()
        );
        for z in -1..=1 {
            for x in -1..=1 {
                let generated = generator.generate_biomes([x, z], &mut evaluator).unwrap();
                let biome = Arc::new(if [x, z] == [0, 0] {
                    QuartBiomeChunk::from_values([x, z], 42, 0, 16, generated.values().to_vec())
                        .unwrap()
                } else {
                    generated
                });
                assert_eq!(biome.values().len(), 64);
                assert!(biome.values().iter().all(|id| id.path == "plains"));
                neighbors.insert(biome).unwrap();
            }
        }
        assert_eq!(
            neighbors.biome_at_block(0, -1000, 0).unwrap().path,
            "plains"
        );
        assert_eq!(
            neighbors.biome_at_block(15, 1000, 15).unwrap().path,
            "plains"
        );
        let result = generator
            .generate_surface(&mut data, &mut evaluator, [0, 0], &neighbors, classify)
            .unwrap();
        assert_eq!(result.states.len(), 4096);
        assert!(
            result
                .states
                .iter()
                .all(|v| v.as_str() == Some("minecraft:dirt"))
        );
        let mut wrong = BiomeNeighborhood::new(99, 0, 16).unwrap();
        let biome = Arc::clone(neighbors.chunk([0, 0]).unwrap());
        assert!(wrong.insert(biome).is_err());
        assert!(QuartBiomeChunk::from_values([0, 0], 42, 0, 16, Vec::new()).is_err());
    }

    #[test]
    fn structure_context_reaches_noise_and_surface_rules_and_is_restored() {
        use native_core::beardifier::{BoundingBox, RigidPiece, TerrainAdjustment};
        let mut data = Data;
        let mut definition = definition();
        definition["settings"]["noise_router"]["final_density"] = json!({
            "type":"add","left":-0.25,"right":{"type":"beardifier"}
        });
        definition["settings"]["material_rule"] = json!({
            "type":"ore_vein", "density":{"type":"beardifier"}, "richness":1,
            "filler_gap":-1, "raw_ore_chance":1, "ore_block":"minecraft:dirt",
            "raw_ore_block":"minecraft:dirt", "filler_block":"minecraft:dirt"
        });
        let mut generator =
            TerrainGenerator::with_structure_context(&mut data, &definition, 42, 0, 16).unwrap();
        let without =
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition, 42, 0, 16)
                .unwrap();
        let mut evaluator = DensityEvaluator::default();
        let mut neighbors = generator.biome_neighborhood().unwrap();
        for z in -1..=1 {
            for x in -1..=1 {
                neighbors
                    .insert(Arc::new(
                        generator.generate_biomes([x, z], &mut evaluator).unwrap(),
                    ))
                    .unwrap();
            }
        }
        let bounds = BoundingBox::new([0, 5, 0], [2, 7, 2]).unwrap();
        let structure = Arc::new(Beardifier::new(
            vec![RigidPiece {
                bounds,
                adjustment: TerrainAdjustment::Bury,
                ground_delta: 0,
            }],
            vec![],
            Some(BoundingBox::new([-24, -19, -24], [26, 31, 26]).unwrap()),
        ));
        let plain_noise = generator.generate_noise(&mut evaluator, [0, 0]).unwrap();
        let structured_noise = generator
            .generate_noise_with_structure_context(&mut evaluator, [0, 0], Arc::clone(&structure))
            .unwrap();
        assert_ne!(plain_noise.materials(), structured_noise.materials());
        assert!(evaluator.structure_terrain_context().is_none());
        assert!(
            without
                .generate_noise_with_structure_context(
                    &mut evaluator,
                    [0, 0],
                    Arc::clone(&structure),
                )
                .is_err()
        );
        let previous_noise = Arc::new(Beardifier::new(vec![], vec![], None));
        evaluator.replace_structure_terrain_context(Some(Arc::clone(&previous_noise)));
        assert!(
            generator
                .generate_noise_with_structure_context(
                    &mut evaluator,
                    [i32::MAX, 0],
                    Arc::clone(&structure),
                )
                .is_err()
        );
        assert!(Arc::ptr_eq(
            &previous_noise,
            evaluator.structure_terrain_context().unwrap()
        ));
        evaluator.replace_structure_terrain_context(None);
        let classify = |v: &Value| -> Result<SurfaceBlockKind> {
            Ok(match v.as_str().unwrap() {
                "minecraft:air" => SurfaceBlockKind::Air,
                "minecraft:water" | "minecraft:lava" => SurfaceBlockKind::Fluid,
                _ => SurfaceBlockKind::Solid,
            })
        };
        assert!(
            without
                .generate_surface_with_structure_context(
                    &mut data,
                    &mut evaluator,
                    [0, 0],
                    &neighbors,
                    Arc::clone(&structure),
                    classify
                )
                .is_err()
        );
        let index = (16 + 1) * 16 + 5;
        let plain = generator
            .generate_surface(&mut data, &mut evaluator, [0, 0], &neighbors, classify)
            .unwrap();
        assert_eq!(plain.states[index].as_str(), Some("minecraft:water"));
        let adjusted = generator
            .generate_surface_with_structure_context(
                &mut data,
                &mut evaluator,
                [0, 0],
                &neighbors,
                Arc::clone(&structure),
                classify,
            )
            .unwrap();
        assert_eq!(adjusted.states[index].as_str(), Some("minecraft:dirt"));
        assert!(evaluator.structure_terrain_context().is_none());
        let registry = ["air", "stone", "water", "lava", "dirt"]
            .into_iter()
            .map(|s| format!("minecraft:{s}"))
            .collect();
        let tags =
            native_resources::carver::tags::CarverBlockTags::load(&mut data, &registry).unwrap();
        let mut cache = CarverCache::default();
        let carved = generator
            .generate_carved_surface_with_structure_context(
                &mut data,
                &mut evaluator,
                &mut cache,
                [0, 0],
                &neighbors,
                &tags,
                Arc::clone(&structure),
                |v| {
                    Ok(CarverBlockState {
                        is_air: v.as_str() == Some("minecraft:air"),
                        has_fluid: matches!(v.as_str(), Some("minecraft:water" | "minecraft:lava")),
                    })
                },
            )
            .unwrap();
        assert_eq!(carved.states[index].as_str(), Some("minecraft:dirt"));
        assert!(evaluator.structure_terrain_context().is_none());
        let previous = Arc::new(Beardifier::new(vec![], vec![], None));
        evaluator.replace_structure_terrain_context(Some(Arc::clone(&previous)));
        assert!(
            generator
                .generate_surface_with_structure_context(
                    &mut data,
                    &mut evaluator,
                    [i32::MAX, 0],
                    &neighbors,
                    structure,
                    classify
                )
                .is_err()
        );
        assert!(Arc::ptr_eq(
            &previous,
            evaluator.structure_terrain_context().unwrap()
        ));
    }

    #[test]
    fn carving_surface_repair_uses_structure_context() {
        use native_core::beardifier::{BoundingBox, RigidPiece, TerrainAdjustment};
        let mut data = Data;
        let mut config = definition();
        config["settings"]["material_rule"] = json!({
            "type":"ore_vein", "density":{"type":"beardifier"}, "richness":1,
            "filler_gap":-1, "raw_ore_chance":1, "ore_block":"minecraft:stone",
            "raw_ore_block":"minecraft:stone", "filler_block":"minecraft:stone"
        });
        let mut generator =
            TerrainGenerator::with_structure_context(&mut data, &config, 42, 0, 16).unwrap();
        let registry = ["air", "stone", "water", "lava", "dirt", "grass_block"]
            .into_iter()
            .map(|s| format!("minecraft:{s}"))
            .collect();
        let tags =
            native_resources::carver::tags::CarverBlockTags::load(&mut data, &registry).unwrap();
        let bounds = BoundingBox::new([0, 5, 0], [2, 7, 2]).unwrap();
        let structure = Arc::new(Beardifier::new(
            vec![RigidPiece {
                bounds,
                adjustment: TerrainAdjustment::Bury,
                ground_delta: 0,
            }],
            vec![],
            Some(BoundingBox::new([-24, -19, -24], [26, 31, 26]).unwrap()),
        ));
        let mut evaluator = DensityEvaluator::default();
        let mut mask = CarvingMask::new(1, 8).unwrap();
        native_resources::carver::carve_ellipsoid(
            &mut mask,
            [0, 0],
            [1.5, 6.0, 1.5],
            0.5,
            1.0,
            |_, _, _, y| y != 6,
        )
        .unwrap();
        let index = (16 + 1) * 16;
        let make_chunk = || {
            let mut chunk = SurfaceStageChunk {
                chunk_position: [0, 0],
                min_y: 0,
                height: 16,
                states: vec![Arc::new(json!("minecraft:stone")); 4096],
                fluid_updates: vec![false; 4096],
                noise_postprocessing: None,
                surface_postprocessing: None,
                carver_postprocessing: None,
            };
            chunk.states[index + 5] = Arc::new(json!("minecraft:dirt"));
            chunk.states[index + 6] = Arc::new(json!("minecraft:grass_block"));
            chunk
        };
        let classify = |v: &Value| -> Result<CarverBlockState> {
            Ok(CarverBlockState {
                is_air: v.as_str() == Some("minecraft:air"),
                has_fluid: matches!(v.as_str(), Some("minecraft:water" | "minecraft:lava")),
            })
        };
        let mut plain = make_chunk();
        generator
            .apply_carving_to_surface(
                &mut data,
                &mut evaluator,
                &mut plain,
                &mask,
                &tags,
                classify,
            )
            .unwrap();
        assert_eq!(plain.states[index + 5].as_str(), Some("minecraft:dirt"));
        evaluator.replace_structure_terrain_context(Some(structure));
        let mut adjusted = make_chunk();
        generator
            .apply_carving_to_surface(
                &mut data,
                &mut evaluator,
                &mut adjusted,
                &mask,
                &tags,
                classify,
            )
            .unwrap();
        assert_eq!(adjusted.states[index + 5].as_str(), Some("minecraft:stone"));
        assert_eq!(adjusted.states[index + 6].as_str(), Some("minecraft:water"));
    }

    #[test]
    fn end_chunk_respects_y_dependent_datapack_erosion() {
        let mut data = Data;
        let mut config = definition();
        config["biome_source"] = json!({"type":"minecraft:the_end"});
        config["settings"]["noise_router"]["erosion"] = json!({"type":"gradient","axis":"y",
            "from_coordinate":0,"to_coordinate":16,"from_value":-0.5,"to_value":0.7});
        let mut generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &config, 42, 0, 16).unwrap();
        let chunk = generator
            .generate_biomes([65, 0], &mut DensityEvaluator::default())
            .unwrap();
        let names: Vec<_> = chunk.values()[0..4]
            .iter()
            .map(|id| id.path.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "small_end_islands",
                "end_barrens",
                "end_midlands",
                "end_highlands"
            ]
        );
        for column in chunk.values().chunks_exact(4) {
            assert_eq!(
                column.iter().map(|id| id.path.as_str()).collect::<Vec<_>>(),
                names
            );
        }
        let center = generator
            .generate_biomes([0, 0], &mut DensityEvaluator::default())
            .unwrap();
        assert!(center.values().iter().all(|id| id.path == "the_end"));
    }

    #[test]
    fn biome_generation_ignores_chunk_structure_context() {
        use native_core::beardifier::{BoundingBox, RigidPiece, TerrainAdjustment};
        let mut data = Data;
        let mut config = definition();
        config["biome_source"] = json!({"type":"minecraft:the_end"});
        config["settings"]["noise_router"]["erosion"] =
            json!({"type":"add", "left":-0.5, "right":{"type":"beardifier"}});
        let mut generator =
            TerrainGenerator::with_structure_context(&mut data, &config, 42, 0, 16).unwrap();
        let mut evaluator = DensityEvaluator::default();
        let baseline = generator.generate_biomes([65, 0], &mut evaluator).unwrap();
        let bounds = BoundingBox::new([1040, 0, 0], [1055, 16, 15]).unwrap();
        let structure = Arc::new(Beardifier::new(
            vec![RigidPiece {
                bounds,
                adjustment: TerrainAdjustment::Bury,
                ground_delta: 0,
            }],
            vec![],
            Some(BoundingBox::new([1016, -24, -24], [1079, 40, 39]).unwrap()),
        ));
        evaluator.replace_structure_terrain_context(Some(Arc::clone(&structure)));
        let adjusted = generator.generate_biomes([65, 0], &mut evaluator).unwrap();
        assert_eq!(baseline.values(), adjusted.values());
        assert!(Arc::ptr_eq(
            &structure,
            evaluator.structure_terrain_context().unwrap()
        ));
        assert!(
            generator
                .generate_biomes([i32::MAX, 0], &mut evaluator)
                .is_err()
        );
        assert!(Arc::ptr_eq(
            &structure,
            evaluator.structure_terrain_context().unwrap()
        ));
    }

    #[test]
    fn fresh_structure_batch_runs_hut_features_and_retains_mobs() {
        use native_resources::{
            carver::tags::CarverBlockTags, cat_variants::CatSpawnVariants,
            dimension_lighting::GeneratedDimensionLighting, structure_biomes::StructureBiomes,
            structure_piece::swamp_hut::HutMob, structure_placement::StructureSetCache,
        };
        use native_world::loaded::{BlockState, ChunkPos};
        struct HutData {
            predicate: &'static str,
        }
        impl ResourceProvider for HutData {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                let value = match path {
                    "data/example/worldgen/structure/hut.json" => Some(
                        json!({"type":"minecraft:swamp_hut","biomes":["minecraft:plains"],"step":"surface_structures"}),
                    ),
                    "data/example/worldgen/structure_set/hut.json" => Some(
                        json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:hut","weight":1}]}),
                    ),
                    "data/minecraft/worldgen/biome/plains.json" => Some(
                        json!({"has_precipitation":true,"temperature":0.8,"carvers":[],"features":[]}),
                    ),
                    "data/minecraft/cat_variant/black.json" => Some(json!({})),
                    "data/example/cat_variant/structure_cat.json" => {
                        let condition = match self.predicate {
                            "structure" => {
                                json!({"type":"minecraft:structure","structures":"example:hut"})
                            }
                            "biome" => json!({"type":"biome","biomes":"minecraft:plains"}),
                            "moon" => {
                                json!({"type":"minecraft:moon_brightness","range":{"min":0.9}})
                            }
                            _ => unreachable!(),
                        };
                        Some(json!({"spawn_conditions":[{"condition":condition,"priority":0}]}))
                    }
                    "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                    | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json" => {
                        Some(json!({"values":["minecraft:stone","minecraft:dirt"]}))
                    }
                    _ => None,
                };
                match value {
                    Some(value) => Ok(Some(serde_json::to_vec(&value)?)),
                    None => Data.read_data(path),
                }
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                match folder {
                    "worldgen/structure" => Ok(vec![ResourceId::parse("example:hut")?]),
                    "cat_variant" => Ok(vec![
                        ResourceId::parse("minecraft:black")?,
                        ResourceId::parse("example:structure_cat")?,
                    ]),
                    "cat_sound_variant" => Ok(vec![ResourceId::parse("minecraft:classic")?]),
                    _ => Data.list_data(folder),
                }
            }
        }
        for (fail_mob, native_conditions, predicate, phase, expected_variant) in [
            (false, false, "structure", 0, "example:structure_cat"),
            (true, false, "structure", 0, "example:structure_cat"),
            (false, true, "structure", 0, "example:structure_cat"),
            (false, true, "biome", 0, "example:structure_cat"),
            (false, true, "moon", 0, "example:structure_cat"),
            (false, true, "moon", 4, "minecraft:black"),
        ] {
            let mut data = HutData { predicate };
            let mut config = definition();
            config["settings"]["noise"]["height"] = json!(96);
            config["settings"]["material_rule"] =
                json!({"type":"block","result_state":"minecraft:stone"});
            config["settings"]["noise_router"]["final_density"] = json!({"type":"gradient","axis":"y","from_coordinate":0,"to_coordinate":96,"from_value":1,"to_value":-1});
            let (generator, terrain_generator) =
                TerrainGenerator::paired_with_structure_context(&mut data, &config, 42, 0, 96)
                    .unwrap();
            let structure = ResourceId::parse("example:hut").unwrap();
            let set = ResourceId::parse("example:hut").unwrap();
            let [x, z] = StructureSetCache::default()
                .load(&mut data, &set)
                .unwrap()
                .placement
                .potential_chunk(42, [0, 0]);
            let target = ChunkPos { x, z };
            let requested: Vec<_> = (-1..=1)
                .flat_map(|dz| {
                    (-1..=1).map(move |dx| ChunkPos {
                        x: x + dx,
                        z: z + dz,
                    })
                })
                .collect();
            let rules = StructureBiomes::load(&mut data, [structure.clone()]).unwrap();
            let mut structures =
                structure_batch::StructureGenerationBatch::new(generator, rules, vec![set])
                    .unwrap();
            let preparation = structure_batch::StructurePreparationPlan::new(
                requested
                    .iter()
                    .copied()
                    .map(|pos| (pos, schedule::GenerationStage::Features)),
            )
            .unwrap();
            preparation.request_structures(&mut structures).unwrap();
            while structures
                .step(&mut data, &mut |value| {
                    let name = value.as_str().unwrap();
                    Ok(BlockHeightFlags {
                        is_air: name == "minecraft:air",
                        blocks_motion: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                        blocks_motion_no_leaves: matches!(
                            name,
                            "minecraft:stone" | "minecraft:dirt"
                        ),
                        has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                    })
                })
                .unwrap()
                .is_some()
            {}
            let blocks: BTreeSet<_> = [
                "air",
                "cave_air",
                "void_air",
                "bedrock",
                "stone",
                "dirt",
                "water",
                "lava",
                "spruce_planks",
                "oak_log",
                "oak_fence",
                "spruce_stairs",
                "potted_red_mushroom",
                "crafting_table",
                "cauldron",
            ]
            .into_iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
            let tags = CarverBlockTags::load(&mut data, &blocks).unwrap();
            let mut batch = preparation
                .into_expandable_terrain_batch(
                    structures,
                    terrain_generator,
                    tags,
                    "minecraft:overworld",
                )
                .unwrap();
            let before = batch.structure_starts(target).unwrap()[&structure].bounds;
            let lighting = GeneratedDimensionLighting {
                dimension: ResourceId::parse("minecraft:overworld").unwrap(),
                dimension_type: None,
                inline_dimension_type: None,
                min_y: 0,
                height: 96,
                has_skylight: true,
                ambient_light: Some(0.0),
            };
            batch
                .enable_decoration(&mut data, &BTreeSet::new(), blocks, &lighting)
                .unwrap();
            for &pos in &requested {
                batch.request_features(pos).unwrap();
            }
            let variants = CatSpawnVariants::load_active(&mut data).unwrap();
            let conditions = variants.prepare_world_conditions(&mut data).unwrap();
            let moon = native_resources::moon_phase::Environment {
                base: native_resources::moon_phase::Phase::FullMoon,
                biomes: BTreeMap::from([("minecraft:plains".into(), Some(Some(if phase == 4 { native_resources::moon_phase::Phase::NewMoon } else { native_resources::moon_phase::Phase::FullMoon })))]),
                has_biome_layer: true,
                tracks: vec![native_resources::moon_phase::Track::parse(&json!({"clock":"example:clock", "period_ticks":20}), &json!({"keyframes":[{"ticks":0,"value":"new_moon"},{"ticks":10,"value":"full_moon"}]})).unwrap()],
            };
            if predicate == "moon" {
                let ticks = if phase == 4 { 10 } else { 0 };
                assert_ne!(
                    moon.sample_static(Some("minecraft:plains")),
                    moon.sample(Some("minecraft:plains"), |_| Some(ticks))
                );
            }
            let mut construct = |mob| {
                ensure!(!fail_mob, "injected mob initialization failure");
                let (id, seed) = match mob {
                    HutMob::Witch => ("minecraft:witch", 1),
                    HutMob::Cat => ("minecraft:cat", 2),
                };
                FreshCreatureRandom::from_seed(&ResourceId::parse(id)?, seed)
            };
            let mut condition =
                |key: &crate::worldgen::structure_batch::TerrainStartKey,
                 pos: [i32; 3],
                 _: &native_world::loaded::World,
                 value: &Value,
                 bounds: native_core::beardifier::BoundingBox,
                 _: &[crate::worldgen::structure_batch::StructurePieceRevision]|
                 -> Result<bool> {
                    assert_eq!(key, &(structure.clone(), target));
                    assert_eq!(value["type"], "minecraft:structure");
                    assert_ne!(bounds.min[1], before.min[1]);
                    assert!(
                        (0..3)
                            .all(|axis| (bounds.min[axis]..=bounds.max[axis]).contains(&pos[axis]))
                    );
                    Ok(true)
                };
            let mut saw_failure = false;
            loop {
                let previous = batch.snapshot();
                let mut classify = |value: &Value| {
                    let name = value.as_str().unwrap();
                    Ok(CarverBlockState {
                        is_air: name == "minecraft:air",
                        has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                    })
                };
                let mut resolve = |value: &Value| {
                    Ok(BlockState {
                        name: value.as_str().unwrap().into(),
                        properties: BTreeMap::new(),
                    })
                };
                let result = if native_conditions && predicate == "moon" {
                    batch.step_with_hut_static_environment(
                        &mut data,
                        &mut classify,
                        &mut resolve,
                        &variants,
                        &conditions,
                        &moon,
                    )
                } else if native_conditions {
                    batch.step_with_native_hut_support(
                        &mut data,
                        &mut classify,
                        &mut resolve,
                        &variants,
                        &conditions,
                        phase,
                    )
                } else {
                    batch.step_with_hut_support(
                        &mut data,
                        &mut classify,
                        &mut resolve,
                        &variants,
                        &mut construct,
                        &mut condition,
                    )
                };
                match result {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(error) => {
                        assert!(fail_mob, "unexpected generation failure: {error:#}");
                        assert!(
                            format!("{error:#}").contains("injected mob initialization failure")
                        );
                        assert!(Arc::ptr_eq(&previous.unwrap(), &batch.snapshot().unwrap()));
                        assert!(batch.structure_starts(target).is_none());
                        saw_failure = true;
                        break;
                    }
                }
            }
            if fail_mob {
                assert!(saw_failure);
                continue;
            }
            let start = &batch.structure_starts(target).unwrap()[&structure];
            assert_ne!(start.bounds.min[1], before.min[1]);
            let entity_count: usize = requested
                .iter()
                .map(|&pos| batch.recorded_generated_entities(pos).unwrap().len())
                .sum();
            assert_eq!(entity_count, 2);
            let cats: Vec<_> = requested.iter().flat_map(|&pos| batch.recorded_generated_entities(pos).unwrap().iter()).filter(|entity| matches!(entity.get("id"), Some(native_persistence::nbt::Tag::String(id)) if id.matches("minecraft:cat"))).collect();
            assert_eq!(cats.len(), 1);
            assert!(
                matches!(cats[0].get("variant"), Some(native_persistence::nbt::Tag::String(id)) if id.matches(expected_variant))
            );
            let world = batch.snapshot().unwrap();
            assert!((start.bounds.min[0]..=start.bounds.max[0]).any(|x| {
                (start.bounds.min[1]..=start.bounds.max[1]).any(|y| {
                    (start.bounds.min[2]..=start.bounds.max[2]).any(|z| {
                        world
                            .block(x, y, z)
                            .is_some_and(|block| block.name == "minecraft:spruce_planks")
                    })
                })
            }));
            let structure_data = batch.structure_data(target).unwrap();
            let children = match structure_data
                .get("starts")
                .unwrap()
                .get("example:hut")
                .unwrap()
                .get("Children")
                .unwrap()
            {
                native_persistence::nbt::Tag::List { values, .. } => values,
                _ => panic!("hut children are not a list"),
            };
            assert_eq!(
                children[0].get("Witch"),
                Some(&native_persistence::nbt::Tag::Byte(1))
            );
            assert_eq!(
                children[0].get("Cat"),
                Some(&native_persistence::nbt::Tag::Byte(1))
            );
            assert_eq!(
                children[0].get("BB"),
                Some(&native_persistence::nbt::Tag::IntArray(
                    start
                        .bounds
                        .min
                        .into_iter()
                        .chain(start.bounds.max)
                        .collect()
                ))
            );
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_structure_batch_schedules_ocean_ruin_decoration() -> Result<()> {
        run_ocean_structure_batch(false, false)?;
        run_ocean_structure_batch(true, false)?;
        run_ocean_structure_batch(true, true)
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_batch_automatically_decorates_or_rolls_back_jigsaw() -> Result<()> {
        run_fresh_template_batch(0, None)
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
    fn fresh_batch_records_vanilla_jigsaw_cushion() -> Result<()> {
        run_fresh_template_batch(32, None)
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_batch_records_vanilla_jigsaw_armor_stand() -> Result<()> {
        run_fresh_template_batch(34, None)
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
    fn fresh_batch_records_vanilla_jigsaw_villager() -> Result<()> {
        run_fresh_template_batch(35, None)?;
        run_fresh_template_batch(36, None)
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_batch_automatically_decorates_ruined_portal() -> Result<()> {
        run_fresh_template_batch(9, None)
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_batch_automatically_decorates_shipwreck() -> Result<()> {
        run_fresh_template_batch(30, None)?;
        run_fresh_template_batch(30, Some(0))
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_batch_records_shipwreck_template_cushion() -> Result<()> {
        run_fresh_template_batch(30, Some(1))
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn fresh_batch_decorates_installed_shipwreck_template() -> Result<()> {
        run_fresh_template_batch(31, None)
    }

    fn java_rewrite_generated_shipwreck_regions(
        game: &std::path::Path,
        directory: &std::path::Path,
        template: &str,
        positions: &BTreeSet<native_world::loaded::ChunkPos>,
    ) -> Result<()> {
        use std::{path::PathBuf, process::Command};
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let classes = tempfile::tempdir()?;
        let version = game.join("versions/26.3");
        let metadata: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(
            metadata["id"] == "26.3",
            "wrong installed Minecraft version"
        );
        let mut paths = vec![version.join("26.3.jar"), classes.path().to_path_buf()];
        for library in metadata["libraries"]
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
        let source = classes.path().join("GeneratedShipwreckRegionOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/GeneratedShipwreckRegionOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java compile: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let mut command = Command::new(java.join("java.exe"));
        command
            .arg("-cp")
            .arg(classpath)
            .arg("GeneratedShipwreckRegionOracle")
            .arg(directory)
            .arg(template);
        for pos in positions {
            command.arg(pos.x.to_string()).arg(pos.z.to_string());
        }
        let output = command.output()?;
        ensure!(
            output.status.success(),
            "Java shipwreck region: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn java_rewrite_generated_entity_region(
        game: &std::path::Path,
        directory: &std::path::Path,
        pos: native_world::loaded::ChunkPos,
        class: &str,
        code: &str,
    ) -> Result<()> {
        use std::{path::PathBuf, process::Command};
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let classes = tempfile::tempdir()?;
        let version = game.join("versions/26.3");
        let metadata: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(
            metadata["id"] == "26.3",
            "wrong installed Minecraft version"
        );
        let mut paths = vec![version.join("26.3.jar"), classes.path().to_path_buf()];
        for library in metadata["libraries"]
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
        let source = classes.path().join(format!("{class}.java"));
        std::fs::write(&source, code)?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java compile: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(classpath)
            .arg(class)
            .arg(directory)
            .arg(pos.x.to_string())
            .arg(pos.z.to_string())
            .output()?;
        ensure!(
            output.status.success(),
            "Java entity region: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn canonical_nbt(tag: native_persistence::nbt::Tag) -> native_persistence::nbt::Tag {
        use native_persistence::nbt::Tag;
        match tag {
            Tag::Compound(fields) => {
                let mut fields: Vec<_> = fields
                    .into_iter()
                    .map(|(key, value)| (key, canonical_nbt(value)))
                    .collect();
                fields.sort_by(|(a, _), (b, _)| a.0.cmp(&b.0));
                Tag::Compound(fields)
            }
            Tag::List {
                element_type,
                values,
            } => Tag::List {
                element_type,
                values: values.into_iter().map(canonical_nbt).collect(),
            },
            other => other,
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_batch_decorates_installed_ruined_portal_template() -> Result<()> {
        run_fresh_template_batch(10, None)
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn fresh_portal_batch_records_only_successful_entity_clips() -> Result<()> {
        run_fresh_template_batch(9, Some(500))?;
        run_fresh_template_batch(9, Some(0))
    }

    fn run_fresh_template_batch(portal_kind: u8, entity_anchor: Option<i32>) -> Result<()> {
        use flate2::{Compression, write::GzEncoder};
        use native_persistence::{
            heightmap::BlockHeightFlags,
            nbt::{self, NamedTag, Tag, TagType},
        };
        use native_resources::{
            carver::tags::CarverBlockTags, dimension_lighting::GeneratedDimensionLighting,
            structure_biomes::StructureBiomes, structure_placement::StructureSetCache,
        };
        use native_world::loaded::{BlockState, ChunkPos};
        use std::io::Write;

        struct FixtureData {
            vanilla: native_resources::packs::ResourceStack,
            template: Vec<u8>,
            terrain_matching: bool,
            feature_kind: u8,
        }
        impl ResourceProvider for FixtureData {
            fn read_asset(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                self.vanilla.read_asset(path)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                let value = match path {
                    "data/example/worldgen/structure/test.json" => {
                        Some(if (30..=31).contains(&self.feature_kind) {
                            json!({"type":"minecraft:shipwreck","biomes":["minecraft:plains"],"step":"surface_structures","is_beached":false})
                        } else if (9..=29).contains(&self.feature_kind) {
                            json!({"type":"minecraft:ruined_portal","biomes":["minecraft:plains"],"step":"surface_structures",
                            "setups":[{"placement":"on_land_surface","air_pocket_probability":0.0,
                                "mossiness":0.0,"overgrown":false,"vines":false,"can_be_cold":false,
                                "replace_with_blackstone":false,"weight":1.0}]})
                        } else {
                            json!({"type":"minecraft:jigsaw","biomes":["minecraft:plains"],"step":"surface_structures","start_pool":"example:test","size":1,"start_height":{"absolute":8},"use_expansion_hack":false,"max_distance_from_center":80,"liquid_settings":"ignore_waterlogging"})
                        })
                    }
                    "data/example/worldgen/structure_set/test.json" => Some(
                        json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:test","weight":1}]}),
                    ),
                    "data/example/worldgen/template_pool/test.json" => {
                        let projection = if self.terrain_matching {
                            "terrain_matching"
                        } else {
                            "rigid"
                        };
                        let element = match self.feature_kind {
                            1 => {
                                json!({"element_type":"minecraft:feature_pool_element","feature":{"feature":{"type":"minecraft:simple_block","to_place":{"id":"minecraft:melon"}},"placement":[]},"projection":projection})
                            }
                            2 => {
                                json!({"element_type":"minecraft:feature_pool_element","feature":"example:test","projection":projection})
                            }
                            3 => {
                                json!({"element_type":"minecraft:feature_pool_element","feature":{"feature":{"type":"minecraft:simple_block","to_place":{"id":"minecraft:melon"}},"placement":[{"type":"minecraft:block_predicate_filter","predicate":{"type":"minecraft:matching_block_tag","tag":"minecraft:dirt"}}]},"projection":projection})
                            }
                            4 => {
                                json!({"element_type":"minecraft:feature_pool_element","feature":"minecraft:pile_hay","projection":projection})
                            }
                            5..=8 => {
                                let feature = match self.feature_kind {
                                    5 => "minecraft:pile_snow",
                                    6 => "minecraft:pile_pumpkin",
                                    7 => "minecraft:pile_melon",
                                    _ => "minecraft:pile_ice",
                                };
                                json!({"element_type":"minecraft:feature_pool_element","feature":feature,"projection":projection})
                            }
                            _ => {
                                json!({"element_type":"minecraft:single_pool_element","location":"example:test","processors":"minecraft:empty","projection":projection})
                            }
                        };
                        Some(
                            json!({"fallback":"minecraft:empty","elements":[{"weight":1,"element":element}]}),
                        )
                    }
                    "data/example/worldgen/placed_feature/test.json" => Some(
                        json!({"feature":{"type":"minecraft:simple_block","to_place":{"id":"minecraft:melon"}},"placement":[]}),
                    ),
                    "data/minecraft/worldgen/biome/plains.json" => Some(
                        json!({"has_precipitation":true,"temperature":0.8,"carvers":[],"features":[]}),
                    ),
                    _ => None,
                };
                if let Some(value) = value {
                    return Ok(Some(serde_json::to_vec(&value)?));
                }
                if path == "data/example/structure/test.nbt" {
                    return Ok(Some(self.template.clone()));
                }
                if self.feature_kind == 9
                    && path.starts_with("data/minecraft/structure/ruined_portal/")
                {
                    return Ok(Some(self.template.clone()));
                }
                if self.feature_kind == 30
                    && path.starts_with("data/minecraft/structure/shipwreck/")
                {
                    return Ok(Some(self.template.clone()));
                }
                if path.starts_with("data/minecraft/tags/") {
                    return self.vanilla.read_data(path);
                }
                if let Some(bytes) = Data.read_data(path)? {
                    return Ok(Some(bytes));
                }
                self.vanilla.read_data(path)
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                match folder {
                    "worldgen/structure" => Ok(vec![ResourceId::parse("example:test")?]),
                    "worldgen/biome" => Ok(vec![ResourceId::parse("minecraft:plains")?]),
                    _ => self.vanilla.list_data(folder),
                }
            }
        }
        let list = |element_type, values| Tag::List {
            element_type,
            values,
        };
        let mut installed_templates = BTreeSet::new();
        for (unsupported, terrain_matching, block_name, feature_kind) in [
            (false, false, "minecraft:stone_bricks", 0),
            (true, false, "minecraft:stone_bricks", 0),
            (false, true, "minecraft:stone_bricks", 0),
            (true, true, "minecraft:stone_bricks", 0),
            (false, false, "minecraft:chest", 0),
            (false, true, "minecraft:chest", 0),
            (false, false, "minecraft:deepslate", 0),
            (false, true, "minecraft:deepslate", 0),
            (false, false, "minecraft:gray_wool", 0),
            (false, false, "minecraft:oak_planks", 0),
            (false, false, "minecraft:oak_log", 0),
            (false, false, "minecraft:oak_slab", 0),
            (false, true, "minecraft:oak_stairs", 0),
            (false, false, "minecraft:oak_fence", 0),
            (false, true, "minecraft:spruce_fence", 0),
            (false, false, "minecraft:oak_fence_gate", 0),
            (false, true, "minecraft:spruce_fence_gate", 0),
            (false, false, "minecraft:oak_door", 0),
            (false, true, "minecraft:spruce_door", 0),
            (false, false, "minecraft:torch", 0),
            (false, true, "minecraft:wall_torch", 0),
            (false, false, "minecraft:glass", 0),
            (false, true, "minecraft:glass_pane", 0),
            (false, false, "minecraft:red_stained_glass_pane", 0),
            (false, false, "minecraft:exposed_copper_bars", 0),
            (false, false, "minecraft:sandstone_slab", 0),
            (false, true, "minecraft:stripped_spruce_log", 0),
            (false, false, "minecraft:deepslate_tile_slab", 0),
            (false, true, "minecraft:deepslate_tile_slab", 0),
            (false, false, "minecraft:melon", 1),
            (false, true, "minecraft:melon", 2),
            (false, false, "minecraft:melon", 3),
            (false, false, "minecraft:hay_block", 4),
            (false, false, "minecraft:snow", 5),
            (false, false, "minecraft:pumpkin", 6),
            (false, false, "minecraft:melon", 7),
            (false, false, "minecraft:packed_ice", 8),
            (false, false, "minecraft:obsidian", 9),
            (true, false, "minecraft:obsidian", 9),
            (false, false, "minecraft:oak_planks", 30),
            (true, false, "minecraft:oak_planks", 30),
            (false, false, "minecraft:oak_planks", 31),
            (false, false, "minecraft:stone_bricks", 32),
            (false, false, "minecraft:stone_bricks", 34),
            (false, false, "minecraft:stone_bricks", 35),
            (false, false, "minecraft:stone_bricks", 36),
        ]
        .into_iter()
        .chain((10u8..=29).map(|kind| (false, false, "minecraft:obsidian", kind)))
        .filter(|(unsupported, _, _, kind)| {
            if entity_anchor.is_some() && *unsupported {
                false
            } else if portal_kind == 0 {
                !(9..=29).contains(kind) && !matches!(*kind, 32 | 34 | 35 | 36)
            } else if portal_kind == 10 {
                (10..=29).contains(kind)
            } else {
                *kind == portal_kind
            }
        }) {
            let chest = block_name == "minecraft:chest";
            let mut block = vec![
                (
                    "pos".into(),
                    list(TagType::Int, vec![Tag::Int(0), Tag::Int(0), Tag::Int(0)]),
                ),
                ("state".into(), Tag::Int(0)),
            ];
            if unsupported {
                block.push(("nbt".into(), Tag::Compound(vec![])));
            } else if chest {
                block.push((
                    "nbt".into(),
                    Tag::Compound(vec![
                        ("id".into(), Tag::String("minecraft:chest".into())),
                        (
                            "LootTable".into(),
                            Tag::String("minecraft:chests/village/village_armorer".into()),
                        ),
                    ]),
                ));
            }
            let template_entities = if matches!(feature_kind, 32 | 34 | 35 | 36)
                || feature_kind == 30 && entity_anchor == Some(1)
            {
                let game = native_resources::default_minecraft_dir()
                    .context("Minecraft directory missing")?;
                let mut resources = native_resources::packs::ResourceStack::open(&game)?;
                let source = native_persistence::structure_template::StructureTemplate::load(
                    &mut resources,
                    &ResourceId::parse(if feature_kind == 34 {
                        "minecraft:village/taiga/houses/taiga_armorer_2"
                    } else if feature_kind == 35 {
                        "minecraft:village/plains/villagers/baby"
                    } else if feature_kind == 36 {
                        "minecraft:village/snowy/villagers/nitwit"
                    } else {
                        "minecraft:abandoned_camp/camp/bamboo_jungle/campsite_bamboo_jungle_1"
                    })?,
                )?
                .context("vanilla entity template missing")?;
                let mut entity = source
                    .entities
                    .first()
                    .context("template entity missing")?
                    .clone();
                let Tag::Compound(fields) = &mut entity else {
                    anyhow::bail!("template entity is not a compound");
                };
                for (name, value) in fields {
                    if name.matches("blockPos") {
                        *value = list(TagType::Int, vec![Tag::Int(0), Tag::Int(0), Tag::Int(0)]);
                    } else if name.matches("pos") {
                        *value = list(
                            TagType::Double,
                            vec![Tag::Double(0.5), Tag::Double(0.9375), Tag::Double(0.5)],
                        );
                    }
                }
                vec![entity]
            } else {
                entity_anchor
                    .map(|x| {
                        Tag::Compound(vec![
                            (
                                "blockPos".into(),
                                list(TagType::Int, vec![Tag::Int(x), Tag::Int(0), Tag::Int(0)]),
                            ),
                            (
                                "pos".into(),
                                list(
                                    TagType::Double,
                                    vec![
                                        Tag::Double(f64::from(x) + 0.5),
                                        Tag::Double(0.5),
                                        Tag::Double(0.5),
                                    ],
                                ),
                            ),
                            (
                                "nbt".into(),
                                Tag::Compound(vec![(
                                    "id".into(),
                                    Tag::String("minecraft:pig".into()),
                                )]),
                            ),
                        ])
                    })
                    .into_iter()
                    .collect()
            };
            let document = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    (
                        "size".into(),
                        list(TagType::Int, vec![Tag::Int(1), Tag::Int(1), Tag::Int(1)]),
                    ),
                    (
                        "palette".into(),
                        list(
                            TagType::Compound,
                            vec![Tag::Compound(vec![(
                                "id".into(),
                                Tag::String(block_name.into()),
                            )])],
                        ),
                    ),
                    (
                        "blocks".into(),
                        list(TagType::Compound, vec![Tag::Compound(block)]),
                    ),
                    (
                        "entities".into(),
                        list(TagType::Compound, template_entities),
                    ),
                ]),
            };
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&nbt::write(&document)?)?;
            let game =
                native_resources::default_minecraft_dir().context("Minecraft directory missing")?;
            let mut vanilla = native_resources::packs::ResourceStack::open(&game)?;
            let blocks = vanilla.vanilla_block_ids()?;
            let registry = vanilla.vanilla_generated_block_registry()?;
            let mut data = FixtureData {
                vanilla,
                template: encoder.finish()?,
                terrain_matching,
                feature_kind,
            };
            let mut terrain_definition = definition();
            if matches!(feature_kind, 31 | 32 | 35 | 36) {
                terrain_definition["settings"]["disable_mob_generation"] = json!(true);
            }
            if (4..=31).contains(&feature_kind) {
                terrain_definition["settings"]["noise_router"]["final_density"] = json!({
                    "type":"minecraft:gradient", "axis":"y", "from_coordinate":7, "to_coordinate":8,
                    "from_value":1.0, "to_value":-1.0
                });
            }
            let height = if (10..=29).contains(&feature_kind) || feature_kind == 31 {
                48
            } else {
                16
            };
            let seed = 42 + i64::from(feature_kind.saturating_sub(10));
            terrain_definition["settings"]["noise"]["height"] = json!(height);
            let (generator, terrain_generator) = TerrainGenerator::paired_with_structure_context(
                &mut data,
                &terrain_definition,
                seed,
                0,
                height,
            )?;
            let structure = ResourceId::parse("example:test")?;
            let mut cache = StructureSetCache::default();
            let [x, z] = cache
                .load(&mut data, &structure)?
                .placement
                .potential_chunk(seed, [0, 0]);
            let source = ChunkPos { x, z };
            let rules = StructureBiomes::load(&mut data, [structure.clone()])?;
            let mut structures = structure_batch::StructureGenerationBatch::new(
                generator,
                rules,
                vec![structure.clone()],
            )?;
            let mut classify_structure = |value: &Value| -> Result<BlockHeightFlags> {
                let name = value.as_str().context("expected block")?;
                Ok(BlockHeightFlags {
                    is_air: name == "minecraft:air",
                    blocks_motion: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                    blocks_motion_no_leaves: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                    has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                })
            };
            let target = if (30..=31).contains(&feature_kind) {
                structures.request_starts(source)?;
                while structures
                    .step(&mut data, &mut classify_structure)?
                    .is_some()
                {}
                let bounds = structures
                    .shipwreck_starts(source)
                    .context("missing shipwreck")?[&structure]
                    .bounds;
                ChunkPos {
                    x: (bounds.min[0] + (bounds.max[0] - bounds.min[0]) / 2).div_euclid(16),
                    z: (bounds.min[2] + (bounds.max[2] - bounds.min[2]) / 2).div_euclid(16),
                }
            } else if (10..=29).contains(&feature_kind) {
                structures.request_starts(source)?;
                while structures
                    .step(&mut data, &mut classify_structure)?
                    .is_some()
                {}
                let bounds = structures
                    .ruined_portal_starts(source)
                    .context("missing portal")?[&structure]
                    .piece
                    .bounds;
                let center =
                    |axis: usize| bounds.min[axis] + (bounds.max[axis] - bounds.min[axis] + 1) / 2;
                ChunkPos {
                    x: center(0).div_euclid(16),
                    z: center(2).div_euclid(16),
                }
            } else {
                source
            };
            let save_targets: BTreeSet<_> = [source, target].into_iter().collect();
            let light_targets: BTreeSet<_> = if matches!(feature_kind, 31 | 32 | 35 | 36) {
                save_targets
                    .iter()
                    .flat_map(|pos| {
                        (-1..=1).flat_map(move |dz| {
                            (-1..=1).map(move |dx| ChunkPos {
                                x: pos.x + dx,
                                z: pos.z + dz,
                            })
                        })
                    })
                    .collect()
            } else {
                BTreeSet::new()
            };
            let preparation = structure_batch::StructurePreparationPlan::new(
                [(target, schedule::GenerationStage::Features)]
                    .into_iter()
                    .chain(
                        light_targets
                            .iter()
                            .copied()
                            .map(|pos| (pos, schedule::GenerationStage::InitializeLight)),
                    ),
            )?;
            preparation.request_structures(&mut structures)?;
            while structures
                .step(&mut data, &mut classify_structure)?
                .is_some()
            {}
            if (10..=29).contains(&feature_kind) {
                installed_templates.insert(
                    structures
                        .ruined_portal_starts(source)
                        .context("missing portal")?[&structure]
                        .piece
                        .template
                        .clone(),
                );
            }
            let portal_bounds = if (9..=29).contains(&feature_kind) {
                Some(
                    structures
                        .ruined_portal_starts(source)
                        .context("missing portal")?[&structure]
                        .piece
                        .bounds,
                )
            } else {
                None
            };
            let mut origin = if (30..=31).contains(&feature_kind) {
                structures
                    .shipwreck_starts(source)
                    .context("missing shipwreck")?[&structure]
                    .piece
                    .position
            } else if (9..=29).contains(&feature_kind) {
                structures
                    .ruined_portal_starts(source)
                    .context("missing portal")?[&structure]
                    .piece
                    .position
            } else {
                structures.jigsaw_starts(target).context("missing jigsaw")?[&structure].pieces[0]
                    .origin
            };
            if terrain_matching && feature_kind == 0 {
                origin[1] = 15;
            }
            let tags = CarverBlockTags::load(&mut data, &blocks)?;
            let mut batch = preparation.into_expandable_terrain_batch(
                structures,
                terrain_generator,
                tags,
                "minecraft:overworld",
            )?;
            let lighting = GeneratedDimensionLighting {
                dimension: ResourceId::parse("minecraft:overworld")?,
                dimension_type: None,
                inline_dimension_type: None,
                min_y: 0,
                height,
                has_skylight: true,
                ambient_light: Some(0.0),
            };
            let placed_features = match feature_kind {
                2 => BTreeSet::from([ResourceId::parse("example:test")?]),
                4 => BTreeSet::from([ResourceId::parse("minecraft:pile_hay")?]),
                5 => BTreeSet::from([ResourceId::parse("minecraft:pile_snow")?]),
                6 => BTreeSet::from([ResourceId::parse("minecraft:pile_pumpkin")?]),
                7 => BTreeSet::from([ResourceId::parse("minecraft:pile_melon")?]),
                8 => BTreeSet::from([ResourceId::parse("minecraft:pile_ice")?]),
                _ => BTreeSet::new(),
            };
            batch.enable_decoration(&mut data, &placed_features, blocks.clone(), &lighting)?;
            batch.enable_light_initialization(registry)?;
            batch.request_features(target)?;
            if matches!(feature_kind, 31 | 32 | 35 | 36) {
                batch.request_light_initialization_many(light_targets.iter().copied())?;
            }
            let mut failed = false;
            loop {
                let before = batch.snapshot();
                let result = batch.step(
                    &mut data,
                    &mut |value| {
                        let name = value.as_str().context("expected block")?;
                        Ok(CarverBlockState {
                            is_air: name == "minecraft:air",
                            has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                        })
                    },
                    &mut |value| {
                        let name = value.as_str().context("expected block")?;
                        Ok(BlockState {
                            name: name.into(),
                            properties: BTreeMap::new(),
                        })
                    },
                );
                match result {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(error) if unsupported || entity_anchor == Some(0) => {
                        ensure!(
                            format!("{error:#}").contains(
                                if entity_anchor == Some(0) && feature_kind == 30 {
                                    "structure template entity placement is not yet supported"
                                } else if entity_anchor == Some(0) {
                                    "portal template entity placement is unsupported"
                                } else if feature_kind == 30 {
                                    "wood block entity is unsupported"
                                } else if feature_kind == 9 {
                                    "portal block entities are not yet supported"
                                } else {
                                    "jigsaw block entity placement"
                                }
                            ),
                            "unexpected failure: {error:#}"
                        );
                        let before = before.context("missing pre-failure terrain")?;
                        assert!(Arc::ptr_eq(
                            &before,
                            &batch.snapshot().context("missing terrain")?
                        ));
                        assert_ne!(
                            batch.schedule().completed(target),
                            Some(schedule::GenerationStage::Features)
                        );
                        assert!(!batch.recorded_template_feature_for_test(
                            target,
                            &(structure.clone(), source)
                        ));
                        failed = true;
                        break;
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("seed {seed}, fixture {feature_kind}"));
                    }
                }
            }
            assert_eq!(failed, unsupported || entity_anchor == Some(0));
            if !failed {
                assert_eq!(
                    batch.schedule().completed(target),
                    Some(if matches!(feature_kind, 31 | 32 | 35 | 36) {
                        schedule::GenerationStage::InitializeLight
                    } else {
                        schedule::GenerationStage::Features
                    })
                );
                let snapshot = batch.snapshot().context("missing terrain")?;
                if feature_kind == 31 {
                    let start = &batch
                        .shipwreck_starts(source)
                        .context("missing decorated shipwreck")?[&structure];
                    assert!(start.height_adjusted);
                    let found = (0..height).any(|y| {
                        (0..16).any(|dz| {
                            (0..16).any(|dx| {
                                snapshot
                                    .block(target.x * 16 + dx, y, target.z * 16 + dz)
                                    .is_some_and(|state| {
                                        state.name.ends_with("_planks")
                                            || state.name.ends_with("_log")
                                    })
                            })
                        })
                    });
                    assert!(found, "installed shipwreck template was not placed");
                } else if feature_kind == 30 {
                    let start = &batch
                        .shipwreck_starts(source)
                        .context("missing decorated shipwreck")?[&structure];
                    assert!(start.height_adjusted);
                    let [x, y, z] = start.bounds.min;
                    assert_eq!(
                        snapshot
                            .block(x, y, z)
                            .context("missing shipwreck block")?
                            .name,
                        block_name
                    );
                } else if (4..=8).contains(&feature_kind) {
                    let found = (-3..=3).any(|dz| {
                        (-3..=3).any(|dx| {
                            (0..=1).any(|dy| {
                                snapshot
                                    .block(origin[0] + dx, origin[1] + dy, origin[2] + dz)
                                    .is_some_and(|state| state.name == block_name)
                            })
                        })
                    });
                    assert!(found, "{block_name} pile produced no matching blocks");
                } else if (10..=29).contains(&feature_kind) {
                    let bounds = portal_bounds.context("missing portal bounds")?;
                    let found = (bounds.min[0]..=bounds.max[0]).any(|x| {
                        (bounds.min[1]..=bounds.max[1]).any(|y| {
                            (bounds.min[2]..=bounds.max[2]).any(|z| {
                                snapshot.block(x, y, z).is_some_and(|state| {
                                    matches!(
                                        state.name.as_str(),
                                        "minecraft:obsidian" | "minecraft:crying_obsidian"
                                    )
                                })
                            })
                        })
                    });
                    assert!(found, "installed portal template was not placed");
                } else if feature_kind == 9 {
                    let state = snapshot
                        .block(origin[0], origin[1], origin[2])
                        .context("missing placed portal block")?;
                    assert!(matches!(
                        state.name.as_str(),
                        "minecraft:obsidian" | "minecraft:crying_obsidian"
                    ));
                } else {
                    assert_eq!(
                        snapshot
                            .block(origin[0], origin[1], origin[2])
                            .context("missing placed block")?
                            .name,
                        block_name
                    );
                }
                assert_eq!(
                    batch.structure_data(target).is_ok(),
                    feature_kind == 0
                        || feature_kind == 2
                        || (4..=32).contains(&feature_kind)
                        || feature_kind == 34
                        || feature_kind == 35
                        || feature_kind == 36
                );
                if matches!(feature_kind, 35 | 36) {
                    let entities = batch.recorded_generated_entities(target)?;
                    assert_eq!(entities.len(), 1);
                    assert!(
                        matches!(entities[0].get("id"), Some(Tag::String(id)) if id.matches("minecraft:villager"))
                    );
                    assert_eq!(
                        entities[0].get("Age"),
                        Some(&Tag::Int(if feature_kind == 35 { -21359 } else { 0 }))
                    );
                    assert_eq!(
                        entities[0].get("VillagerDataFinalized"),
                        Some(&Tag::Byte(1))
                    );
                }
                if feature_kind == 34 {
                    let entities = batch.recorded_generated_entities(target)?;
                    assert_eq!(entities.len(), 1);
                    assert!(
                        matches!(entities[0].get("id"), Some(Tag::String(id)) if id.matches("minecraft:armor_stand"))
                    );
                    assert!(entities[0].get("equipment").is_some());
                }
                if feature_kind == 30 && entity_anchor == Some(1) {
                    let start = &batch
                        .shipwreck_starts(source)
                        .context("missing shipwreck")?[&structure];
                    let expected_anchor =
                        native_resources::structure_transform::block_world_position(
                            [0; 3],
                            start.piece.position,
                            native_resources::structure_transform::Mirror::None,
                            start.piece.rotation,
                            native_resources::shipwreck::PIVOT,
                        );
                    let entities = batch.recorded_generated_entities(target)?;
                    assert_eq!(entities.len(), 1);
                    assert!(
                        matches!(entities[0].get("id"), Some(Tag::String(id)) if id.matches("minecraft:cushion"))
                    );
                    assert_eq!(
                        entities[0].get("block_pos"),
                        Some(&Tag::IntArray(expected_anchor.to_vec()))
                    );
                }
                if matches!(feature_kind, 32 | 35 | 36) {
                    let entities = batch.recorded_generated_entities(target)?;
                    assert_eq!(entities.len(), 1);
                    if feature_kind == 32 {
                        assert!(
                            matches!(entities[0].get("id"), Some(Tag::String(id)) if id.matches("minecraft:cushion"))
                        );
                        assert_eq!(
                            entities[0].get("block_pos"),
                            Some(&Tag::IntArray(origin.to_vec()))
                        );
                    }
                    let expected = entities.to_vec();
                    batch.seal_for_light_propagation()?;
                    batch.request_light(target)?;
                    while batch
                        .step(
                            &mut data,
                            &mut |_| anyhow::bail!("unexpected terrain"),
                            &mut |_| anyhow::bail!("unexpected state"),
                        )?
                        .is_some()
                    {}
                    batch.request_spawn_without_mobs(target, false)?;
                    while batch
                        .step(
                            &mut data,
                            &mut |_| anyhow::bail!("unexpected terrain"),
                            &mut |_| anyhow::bail!("unexpected state"),
                        )?
                        .is_some()
                    {}
                    assert_eq!(
                        batch.complete_generated_entity_records(target)?,
                        Some(expected.as_slice())
                    );
                    let mut postprocess = batch.begin_generated_postprocessing([target], 0, 0)?;
                    postprocess.set_water_source_conversion(false)?;
                    while !postprocess.poll(target, 256)? {}
                    let processed = postprocess.clone().finish()?;
                    let snapshot = batch.postprocessed_complete_entity_records(&processed)?;
                    assert_eq!(snapshot.get(&target).map(Arc::as_ref), Some(&expected));
                    let mut with_drop = postprocess.finish()?;
                    with_drop.set_block_drops_for_test(test_generated_drops(
                        glam::IVec3::new(target.x * 16 + 8, 8, target.z * 16 + 8),
                        true,
                    ));
                    let mut components =
                        batch.postprocessed_chunk_components(&with_drop, [target])?;
                    let records = components.remove(&target).unwrap().entity_records.unwrap();
                    assert_eq!(&records[..expected.len()], &expected);
                    assert_eq!(records.len(), expected.len() + 1);
                    let mut drafts = batch.postprocessed_chunk_drafts(&with_drop, [target])?;
                    let draft = drafts.remove(&target).unwrap();
                    assert_eq!(draft.entity_records.as_deref(), Some(&*records));
                    assert!(draft.entity_chunk.is_some());
                    assert!(
                        batch
                            .prepare_structure_region_drafts(&with_drop, [target], 1)
                            .is_err()
                    );
                    // Exercise region assembly with a matching inert-event proof.
                    // The synthetic proof isolates this storage test from the
                    // separate generation-batch listener-coverage proof.
                    let position = glam::IVec3::new(target.x * 16 + 8, 8, target.z * 16 + 8);
                    let mut drops = test_generated_drops(position, true);
                    let neighbors: Vec<_> = (-1..=1)
                        .flat_map(|dx| {
                            (-1..=1).map(move |dz| ChunkPos {
                                x: target.x + dx,
                                z: target.z + dz,
                            })
                        })
                        .collect();
                    let mut event_world = (*processed.world).clone();
                    for &pos in &neighbors {
                        event_world.chunks.entry(pos).or_insert_with(|| {
                            Arc::new(native_world::loaded::Chunk {
                                position: pos,
                                status: Some("minecraft:full".into()),
                                block_light_correct: true,
                                sections: BTreeMap::new(),
                            })
                        });
                    }
                    let blocks = neighbors
                        .iter()
                        .copied()
                        .map(|pos| (pos, Vec::new()))
                        .collect();
                    let entities = neighbors
                        .iter()
                        .copied()
                        .map(|pos| (pos, Some(Arc::new(Vec::new()))))
                        .collect();
                    drops.record_destroy_event(
                        position.to_array(),
                        &native_world::loaded::BlockState {
                            name: "minecraft:ladder".into(),
                            properties: BTreeMap::new(),
                        },
                        Arc::new(event_world),
                        &neighbors,
                        blocks,
                        entities,
                    );
                    let proof = drops.certify_inert_events(|_| Ok(true))?;
                    with_drop.set_block_drops_for_test(drops);
                    let expected_entity_chunk = batch
                        .postprocessed_chunk_drafts(&with_drop, [target])?
                        .remove(&target)
                        .unwrap()
                        .entity_chunk
                        .unwrap();
                    let verified = batch
                        .prepare_converted_structure_region_drafts_with_inert_events(
                            &with_drop, 1, &proof,
                        )?;
                    let verified_key = (
                        native_persistence::save::FreshRegionKind::Entities,
                        target.x.div_euclid(32),
                        target.z.div_euclid(32),
                    );
                    let verified_dir = tempfile::tempdir()?;
                    let verified_path = verified_dir
                        .path()
                        .join(format!("r.{}.{}.mca", verified_key.1, verified_key.2));
                    let mut verified_file = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true)
                        .open(&verified_path)?;
                    assert!(
                        verified.regions[&verified_key]
                            .write_staged(&mut verified_file)?
                            .is_empty()
                    );
                    drop(verified_file);
                    let saved = native_persistence::anvil::RegionReader::open(&verified_path)?
                        .read_chunk(target.x, target.z)?
                        .context("verified entity chunk missing")?;
                    assert_eq!(
                        canonical_nbt(saved.value),
                        canonical_nbt(expected_entity_chunk.value)
                    );
                    let prepared =
                        batch.prepare_structure_region_drafts(&processed, [target], 1)?;
                    let key = (
                        native_persistence::save::FreshRegionKind::Entities,
                        target.x.div_euclid(32),
                        target.z.div_euclid(32),
                    );
                    let region = prepared
                        .regions
                        .get(&key)
                        .context("entity region missing")?;
                    let directory = tempfile::tempdir()?;
                    let path = directory.path().join(format!("r.{}.{}.mca", key.1, key.2));
                    let mut file = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true)
                        .open(&path)?;
                    assert!(region.write_staged(&mut file)?.is_empty());
                    drop(file);
                    let (class, code) = if matches!(feature_kind, 35 | 36) {
                        (
                            "GeneratedVillagerRegionOracle",
                            include_str!("../tests/java/GeneratedVillagerRegionOracle.java"),
                        )
                    } else {
                        (
                            "GeneratedCushionRegionOracle",
                            include_str!("../tests/java/GeneratedCushionRegionOracle.java"),
                        )
                    };
                    java_rewrite_generated_entity_region(
                        &game,
                        directory.path(),
                        target,
                        class,
                        code,
                    )?;
                    let saved = native_persistence::anvil::RegionReader::open(&path)?
                        .read_chunk(target.x, target.z)?
                        .context("saved entity chunk missing")?;
                    assert_eq!(
                        canonical_nbt(saved.value),
                        canonical_nbt(
                            native_persistence::generated_chunk::assemble_entity_chunk(
                                target, &expected,
                            )?
                            .value
                        )
                    );
                }
                if (30..=31).contains(&feature_kind) {
                    let structure_data = batch.structure_data(target)?;
                    assert!(batch.structure_reference_sources(target)?.contains(&source));
                    assert!(
                        batch.recorded_template_feature_for_test(
                            target,
                            &(structure.clone(), source)
                        )
                    );
                    if target == source {
                        assert!(
                            structure_data
                                .get("starts")
                                .and_then(|starts| starts.get("example:test"))
                                .and_then(|start| start.get("Children"))
                                .is_some()
                        );
                    }
                    if feature_kind == 31 {
                        batch.seal_for_light_propagation()?;
                        for &pos in &save_targets {
                            batch.request_light(pos)?;
                        }
                        while batch
                            .step(
                                &mut data,
                                &mut |_| anyhow::bail!("unexpected terrain"),
                                &mut |_| anyhow::bail!("unexpected state"),
                            )?
                            .is_some()
                        {}
                        for &pos in &save_targets {
                            batch.request_spawn_without_mobs(pos, false)?;
                            while batch
                                .step(
                                    &mut data,
                                    &mut |_| anyhow::bail!("unexpected terrain"),
                                    &mut |_| anyhow::bail!("unexpected state"),
                                )?
                                .is_some()
                            {}
                        }
                        let mut stage = batch.begin_generated_postprocessing(
                            save_targets.iter().copied(),
                            0,
                            0,
                        )?;
                        stage.set_water_source_conversion(false)?;
                        for &pos in &save_targets {
                            while !stage.poll(pos, 256)? {}
                        }
                        let processed = stage.finish()?;
                        let prepared = batch.prepare_structure_region_drafts(
                            &processed,
                            save_targets.iter().copied(),
                            1,
                        )?;
                        assert_eq!(prepared.chunk_count, save_targets.len());
                        assert!(prepared.referenced_start_chunks.contains(&source));
                        let directory = tempfile::tempdir()?;
                        let mut reopened = BTreeSet::new();
                        for ((kind, rx, rz), draft) in &prepared.regions {
                            if *kind != native_persistence::save::FreshRegionKind::Terrain {
                                continue;
                            }
                            let path = directory.path().join(format!("r.{rx}.{rz}.mca"));
                            let mut file = std::fs::OpenOptions::new()
                                .read(true)
                                .write(true)
                                .create_new(true)
                                .open(&path)?;
                            assert!(draft.write_staged(&mut file)?.is_empty());
                            drop(file);
                        }
                        let template = &batch
                            .shipwreck_starts(source)
                            .context("missing generated shipwreck")?[&structure]
                            .piece
                            .template;
                        java_rewrite_generated_shipwreck_regions(
                            &game,
                            directory.path(),
                            template,
                            &save_targets,
                        )?;
                        let saved_registry = data.vanilla.vanilla_generated_block_registry()?;
                        for (kind, rx, rz) in prepared.regions.keys() {
                            if *kind != native_persistence::save::FreshRegionKind::Terrain {
                                continue;
                            }
                            let path = directory.path().join(format!("r.{rx}.{rz}.mca"));
                            let mut reader = native_persistence::anvil::RegionReader::open(&path)?;
                            for &pos in &save_targets {
                                if pos.x.div_euclid(32) != *rx || pos.z.div_euclid(32) != *rz {
                                    continue;
                                }
                                let chunk = reader
                                    .read_chunk(pos.x, pos.z)?
                                    .context("generated chunk missing")?;
                                assert!(reopened.insert(pos));
                                assert_eq!(
                                    canonical_nbt(
                                        chunk
                                            .value
                                            .get("structures")
                                            .context("structures missing")?
                                            .clone()
                                    ),
                                    canonical_nbt(batch.structure_data(pos)?)
                                );
                                if pos == source {
                                    use super::saved_structure_starts::{
                                        RestoredStructurePiece, RestoredStructureStart,
                                        restore_saved_structure_starts_with_templates,
                                    };
                                    let expected = &batch
                                        .shipwreck_starts(source)
                                        .context("generated shipwreck start missing")?[&structure];
                                    let expected_piece =
                                        super::shipwreck::SavedShipwreckPiece::capture(expected)?
                                            .after_java_reload()?;
                                    let template_id = ResourceId::parse(&expected.piece.template)?;
                                    let starts = chunk
                                        .value
                                        .get("structures")
                                        .and_then(|value| value.get("starts"))
                                        .context("saved shipwreck starts missing")?;
                                    let restored = restore_saved_structure_starts_with_templates(
                                        pos,
                                        Some(starts),
                                        |id| {
                                            ensure!(id == &structure, "unexpected structure");
                                            Ok(Some(json!({"type":"minecraft:shipwreck"})))
                                        },
                                        |id| {
                                            ensure!(
                                                id == &template_id,
                                                "unexpected shipwreck template"
                                            );
                                            Ok(Some(expected.template.size))
                                        },
                                    )?;
                                    let RestoredStructureStart::Present { pieces, .. } =
                                        &restored[&structure]
                                    else {
                                        anyhow::bail!("saved shipwreck start missing")
                                    };
                                    let [RestoredStructurePiece::Shipwreck(piece)] = pieces.as_slice()
                                    else {
                                        anyhow::bail!("saved shipwreck piece missing")
                                    };
                                    assert_eq!(piece, &expected_piece);
                                    let resumed = super::shipwreck::PreparedStart::from_saved_piece(
                                        &mut data.vanilla,
                                        [pos.x, pos.z],
                                        expected.terrain_adjustment,
                                        piece,
                                    )?;
                                    assert_eq!(
                                        super::shipwreck::SavedShipwreckPiece::capture(&resumed)?,
                                        expected_piece
                                    );
                                }
                                let sections =
                                    native_persistence::palette::decode_sections(&chunk.value)?;
                                for y in 0..height {
                                    let blocks = sections
                                        .iter()
                                        .find(|section| i32::from(section.y) == y.div_euclid(16))
                                        .and_then(|section| section.blocks.as_ref())
                                        .context("generated block section missing")?;
                                    let states = blocks.states.iter().map(|state| {
                                        let properties: BTreeMap<_, _> = state.properties.iter()
                                            .map(|(key, value)| (key.to_string_lossy(), value.to_string_lossy()))
                                            .collect();
                                        let (name, properties) = saved_registry.resolve(&json!({
                                            "id": state.name.to_string_lossy(), "properties": properties
                                        }))?;
                                        Ok(BlockState { name, properties })
                                    }).collect::<Result<Vec<_>>>()?;
                                    for z in 0..16 {
                                        for x in 0..16 {
                                            let expected = processed
                                                .world
                                                .block(pos.x * 16 + x, y, pos.z * 16 + z)
                                                .context("postprocessed block missing")?;
                                            let index = x as usize
                                                + z as usize * 16
                                                + y.rem_euclid(16) as usize * 256;
                                            let actual = states
                                                .get(blocks.indices[index] as usize)
                                                .context("saved block missing")?;
                                            assert_eq!(
                                                actual, expected,
                                                "saved block at {pos:?} {x},{y},{z}"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        assert_eq!(reopened, save_targets);
                    }
                }
                if (9..=29).contains(&feature_kind) {
                    assert!(
                        batch.recorded_template_feature_for_test(
                            target,
                            &(structure.clone(), source)
                        )
                    );
                    let saved = batch.structure_data(target)?;
                    if source == target {
                        assert!(
                            saved
                                .get("starts")
                                .and_then(|starts| starts.get("example:test"))
                                .and_then(|start| start.get("Children"))
                                .is_some()
                        );
                    }
                    assert!(batch.structure_reference_sources(target)?.contains(&source));
                }
                if !(9..=31).contains(&feature_kind) {
                    assert!(
                        batch.recorded_template_feature_for_test(
                            target,
                            &(structure.clone(), target)
                        )
                    );
                }
            }
        }
        if portal_kind == 10 {
            assert!(
                installed_templates.len() >= 2,
                "fixture must cover multiple installed templates"
            );
        }
        Ok(())
    }

    fn run_ocean_structure_batch(mixed: bool, dynamic_biomes: bool) -> Result<()> {
        use flate2::{Compression, write::GzEncoder};
        use native_persistence::{
            heightmap::BlockHeightFlags,
            nbt::{self, NamedTag, Tag, TagType},
        };
        use native_resources::{
            carver::tags::CarverBlockTags, dimension_lighting::GeneratedDimensionLighting,
            drowned_spawn::MainHandRoll, ore_feature::OreBlockTags,
            structure_biomes::StructureBiomes, structure_placement::StructureSetCache,
            worldgen_region_random::RegionRandom,
        };
        use native_world::loaded::{BlockState, ChunkPos, World};
        use std::io::Write;
        struct NoDrowned;
        impl Clone for NoDrowned {
            fn clone(&self) -> Self {
                Self
            }
        }
        impl ocean_ruin::DrownedMarkerContext for NoDrowned {
            fn special_multiplier(&mut self, _: [i32; 3], _: &World) -> Result<f32> {
                anyhow::bail!("unexpected drowned")
            }
            fn halloween(&mut self) -> Result<bool> {
                anyhow::bail!("unexpected drowned")
            }
            fn try_existing_chicken(&mut self, _: [i32; 3], _: &World) -> Result<bool> {
                anyhow::bail!("unexpected drowned")
            }
            fn spawn_chicken_jockey(
                &mut self,
                _: [i32; 3],
                _: &World,
                _: &mut RegionRandom,
            ) -> Result<bool> {
                anyhow::bail!("unexpected drowned")
            }
            fn enchant_weapon(
                &mut self,
                _: [i32; 3],
                _: &World,
                _: &mut RegionRandom,
                _: MainHandRoll,
                _: f32,
            ) -> Result<Tag> {
                anyhow::bail!("unexpected drowned")
            }
            fn more_frequent_drowned_biome(&mut self, _: [i32; 3], _: &World) -> Result<bool> {
                anyhow::bail!("unexpected drowned")
            }
            fn spawn_zombie_nautilus(
                &mut self,
                _: [i32; 3],
                _: &World,
                _: &mut RegionRandom,
                _: bool,
            ) -> Result<bool> {
                anyhow::bail!("unexpected drowned")
            }
        }
        impl ocean_ruin::DrownedSpawnEffects for NoDrowned {
            fn try_existing_chicken(&mut self, pos: [i32; 3], world: &World) -> Result<bool> {
                ocean_ruin::DrownedMarkerContext::try_existing_chicken(self, pos, world)
            }
            fn spawn_chicken_jockey(
                &mut self,
                pos: [i32; 3],
                world: &World,
                random: &mut RegionRandom,
                _: &BiomeNeighborhood,
            ) -> Result<bool> {
                ocean_ruin::DrownedMarkerContext::spawn_chicken_jockey(self, pos, world, random)
            }
            fn enchant_weapon(
                &mut self,
                pos: [i32; 3],
                world: &World,
                random: &mut RegionRandom,
                weapon: MainHandRoll,
                special: f32,
            ) -> Result<Tag> {
                ocean_ruin::DrownedMarkerContext::enchant_weapon(
                    self, pos, world, random, weapon, special,
                )
            }
            fn spawn_zombie_nautilus(
                &mut self,
                pos: [i32; 3],
                world: &World,
                random: &mut RegionRandom,
                persistent: bool,
            ) -> Result<bool> {
                ocean_ruin::DrownedMarkerContext::spawn_zombie_nautilus(
                    self, pos, world, random, persistent,
                )
            }
        }
        struct FixtureData {
            vanilla: native_resources::packs::ResourceStack,
            template: Vec<u8>,
            mixed: bool,
        }
        impl ResourceProvider for FixtureData {
            fn read_asset(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                self.vanilla.read_asset(path)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                let json = match path {
                    "data/example/worldgen/structure/ruin.json" => Some(
                        json!({"type":"minecraft:ocean_ruin","biomes":["minecraft:plains"],"step":"surface_structures","biome_temp":"warm","large_probability":0.0,"cluster_probability":0.0}),
                    ),
                    "data/example/worldgen/structure_set/ruin.json" => Some(
                        json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:ruin","weight":1}]}),
                    ),
                    "data/example/worldgen/structure/hut.json" if self.mixed => Some(
                        json!({"type":"minecraft:swamp_hut","biomes":["minecraft:plains"],"step":"surface_structures"}),
                    ),
                    "data/example/worldgen/structure_set/hut.json" if self.mixed => Some(
                        json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:hut","weight":1}]}),
                    ),
                    "data/minecraft/cat_variant/black.json" if self.mixed => Some(json!({})),
                    "data/example/cat_variant/structure_cat.json" if self.mixed => Some(
                        json!({"spawn_conditions":[{"condition":{"type":"minecraft:structure","structures":"example:hut"},"priority":0}]}),
                    ),
                    "data/minecraft/worldgen/biome/plains.json" => Some(
                        json!({"has_precipitation":true,"temperature":0.8,"carvers":[],"features":[]}),
                    ),
                    "data/minecraft/tags/worldgen/biome/more_frequent_drowned_spawns.json" => {
                        Some(json!({"values":[]}))
                    }
                    _ => None,
                };
                if let Some(value) = json {
                    return Ok(Some(serde_json::to_vec(&value)?));
                }
                if path.starts_with("data/minecraft/structure/underwater_ruin/") {
                    return Ok(Some(self.template.clone()));
                }
                if path.starts_with("data/minecraft/tags/") {
                    return self.vanilla.read_data(path);
                }
                if let Some(bytes) = Data.read_data(path)? {
                    return Ok(Some(bytes));
                }
                self.vanilla.read_data(path)
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                match folder {
                    "worldgen/structure" => {
                        let mut ids = vec![ResourceId::parse("example:ruin")?];
                        if self.mixed {
                            ids.push(ResourceId::parse("example:hut")?);
                        }
                        Ok(ids)
                    }
                    "worldgen/biome" => Ok(vec![ResourceId::parse("minecraft:plains")?]),
                    "cat_variant" if self.mixed => Ok(vec![
                        ResourceId::parse("minecraft:black")?,
                        ResourceId::parse("example:structure_cat")?,
                    ]),
                    "cat_sound_variant" if self.mixed => {
                        Ok(vec![ResourceId::parse("minecraft:classic")?])
                    }
                    _ => self.vanilla.list_data(folder),
                }
            }
        }
        let list = |element_type, values| Tag::List {
            element_type,
            values,
        };
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                (
                    "size".into(),
                    list(TagType::Int, vec![Tag::Int(1), Tag::Int(1), Tag::Int(1)]),
                ),
                (
                    "palette".into(),
                    list(
                        TagType::Compound,
                        vec![Tag::Compound(vec![(
                            "id".into(),
                            Tag::String("minecraft:stone_bricks".into()),
                        )])],
                    ),
                ),
                (
                    "blocks".into(),
                    list(
                        TagType::Compound,
                        vec![Tag::Compound(vec![
                            (
                                "pos".into(),
                                list(TagType::Int, vec![Tag::Int(0), Tag::Int(0), Tag::Int(0)]),
                            ),
                            ("state".into(), Tag::Int(0)),
                        ])],
                    ),
                ),
                ("entities".into(), list(TagType::Compound, vec![])),
            ]),
        };
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&nbt::write(&document)?)?;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut vanilla = native_resources::packs::ResourceStack::open(&game)?;
        let blocks = vanilla.vanilla_block_ids()?;
        let registry = vanilla.vanilla_generated_block_registry()?;
        let mut data = FixtureData {
            vanilla,
            template: encoder.finish()?,
            mixed,
        };
        let structure = ResourceId::parse("example:ruin")?;
        let set = ResourceId::parse("example:ruin")?;
        let mut config = definition();
        config["settings"]["noise"]["height"] = json!(96);
        config["settings"]["material_rule"] =
            json!({"type":"block","result_state":"minecraft:stone"});
        config["settings"]["noise_router"]["final_density"] = json!({"type":"gradient","axis":"y","from_coordinate":0,"to_coordinate":96,"from_value":1,"to_value":-1});
        let (generator, terrain_generator) =
            TerrainGenerator::paired_with_structure_context(&mut data, &config, 42, 0, 96)?;
        let [x, z] = StructureSetCache::default()
            .load(&mut data, &set)?
            .placement
            .potential_chunk(42, [0, 0]);
        let target = ChunkPos { x, z };
        let mut expected_region_random = generator.region_random(target);
        let mut kinds = vec![structure.clone()];
        let mut sets = vec![set];
        if mixed {
            kinds.push(ResourceId::parse("example:hut")?);
            sets.push(ResourceId::parse("example:hut")?);
        }
        let rules = StructureBiomes::load(&mut data, kinds)?;
        let mut structures =
            structure_batch::StructureGenerationBatch::new(generator, rules, sets)?;
        let preparation = structure_batch::StructurePreparationPlan::new([(
            target,
            schedule::GenerationStage::Features,
        )])?;
        preparation.request_structures(&mut structures)?;
        while structures
            .step(&mut data, &mut |value| {
                let name = value.as_str().context("expected block")?;
                Ok(BlockHeightFlags {
                    is_air: name == "minecraft:air",
                    blocks_motion: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                    blocks_motion_no_leaves: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                    has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                })
            })?
            .is_some()
        {}
        let captured = structures.capture_starts(target)?;
        assert!(matches!(
            captured.starts()[&structure],
            PreparedStructureStart::OceanRuin(_)
        ));
        if mixed {
            let hut = ResourceId::parse("example:hut")?;
            assert!(matches!(
                captured.starts()[&hut],
                PreparedStructureStart::Simple(_)
            ));
            assert_eq!(captured.reference_bounds().len(), 2);
        }
        let tags = CarverBlockTags::load(&mut data, &blocks)?;
        let mut batch = preparation.into_expandable_terrain_batch(
            structures,
            terrain_generator,
            tags,
            "minecraft:overworld",
        )?;
        let initial = batch
            .ocean_ruin_starts(target)
            .context("ruin start missing")?[&structure]
            .pieces[0]
            .selection
            .position;
        assert_eq!(initial[1], 90);
        let lighting = GeneratedDimensionLighting {
            dimension: ResourceId::parse("minecraft:overworld")?,
            dimension_type: None,
            inline_dimension_type: None,
            min_y: 0,
            height: 96,
            has_skylight: true,
            ambient_light: Some(0.0),
        };
        batch.enable_decoration(&mut data, &BTreeSet::new(), blocks.clone(), &lighting)?;
        let ice = OreBlockTags::load(
            &mut data,
            &blocks,
            &BTreeSet::from([ResourceId::parse("minecraft:ice")?]),
        )?;
        let water = BTreeSet::from([
            "minecraft:water".to_owned(),
            "minecraft:flowing_water".to_owned(),
        ]);
        let bubbles = BTreeSet::new();
        let mut ocean = OceanRuinPlacementContext {
            ice_tags: &ice,
            water_fluids: &water,
            bubble_fluids: &bubbles,
            registry: &registry,
            sea_level: 8,
            region_random: RegionRandom::Legacy(native_core::random::LegacyRandom::new(0)),
            construct: || -> Result<Option<FreshCreatureRandom>> {
                anyhow::bail!("unexpected drowned")
            },
            context: NoDrowned,
        };
        let variants = native_resources::cat_variants::CatSpawnVariants::load_active(&mut data)?;
        let conditions = if mixed {
            Some(variants.prepare_world_conditions(&mut data)?)
        } else {
            None
        };
        let biome_tags = if dynamic_biomes {
            Some(native_resources::drowned_spawn::DrownedBiomeTags::load(
                &mut data,
            )?)
        } else {
            None
        };
        let mut inputs = biome_tags
            .as_ref()
            .map(|biome_tags| ocean_ruin::DrownedPlacementInputs {
                ice_tags: &ice,
                water_fluids: &water,
                bubble_fluids: &bubbles,
                registry: &registry,
                biome_tags,
                sea_level: 8,
                construct: || -> Result<Option<FreshCreatureRandom>> {
                    bail!("unexpected drowned")
                },
                effects: NoDrowned,
                difficulty_at: |_: [i32; 3], _: &World, _: &BiomeNeighborhood| {
                    Ok(ocean_ruin::GenerationDifficultyInputs {
                        difficulty: native_persistence::world::Difficulty::Normal,
                        overworld_clock_time: 0,
                        moon_brightness: 1.0,
                    })
                },
                halloween_at: || Ok(false),
                last_region_random: None,
            });
        batch.request_features(target)?;
        loop {
            let mut classify = |value: &Value| {
                let name = value.as_str().context("expected block")?;
                Ok(CarverBlockState {
                    is_air: name == "minecraft:air",
                    has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                })
            };
            let mut resolve = |value: &Value| {
                Ok(BlockState {
                    name: value.as_str().context("expected block")?.to_owned(),
                    properties: BTreeMap::new(),
                })
            };
            let result = if dynamic_biomes {
                batch.step_with_drowned_environment(
                    &mut data,
                    &mut classify,
                    &mut resolve,
                    inputs.as_mut().context("missing drowned inputs")?,
                    &variants,
                    conditions.as_ref().context("missing cat conditions")?,
                    &|_, _| Ok(0),
                )?
            } else if mixed {
                batch.step_with_native_mixed_environment(
                    &mut data,
                    &mut classify,
                    &mut resolve,
                    &mut ocean,
                    &variants,
                    conditions.as_ref().unwrap(),
                    &|_, _| Ok(0),
                )?
            } else {
                batch.step_with_ocean_support(&mut data, &mut classify, &mut resolve, &mut ocean)?
            };
            if result.is_none() {
                break;
            }
        }
        let start = &batch
            .ocean_ruin_starts(target)
            .context("ruin start missing")?[&structure];
        let position = start.pieces[0].selection.position;
        assert_ne!(position[1], initial[1]);
        assert_eq!(
            batch
                .snapshot()
                .context("missing terrain")?
                .block(position[0], position[1], position[2])
                .context("missing ruin block")?
                .name,
            "minecraft:stone_bricks"
        );
        assert_eq!(
            batch.schedule().completed(target),
            Some(schedule::GenerationStage::Features)
        );
        if mixed {
            if dynamic_biomes {
                assert!(inputs.as_ref().unwrap().last_region_random.is_some());
            }
            assert_eq!(batch.recorded_generated_entities(target)?.len(), 2);
            let data = batch.structure_data(target)?;
            let saved_hut = data
                .get("starts")
                .and_then(|tag| tag.get("example:hut"))
                .context("missing hut")?;
            let Some(native_persistence::nbt::Tag::List { values, .. }) = saved_hut.get("Children")
            else {
                bail!("missing hut children")
            };
            assert_eq!(
                values[0].get("Witch"),
                Some(&native_persistence::nbt::Tag::Byte(1))
            );
            assert_eq!(
                values[0].get("Cat"),
                Some(&native_persistence::nbt::Tag::Byte(1))
            );
            let cat = batch.recorded_generated_entities(target)?.iter().find(|entity| matches!(entity.get("id"), Some(native_persistence::nbt::Tag::String(id)) if id.matches("minecraft:cat"))).context("missing cat")?;
            assert!(
                matches!(cat.get("variant"), Some(native_persistence::nbt::Tag::String(id)) if id.matches("example:structure_cat"))
            );
        } else {
            assert_eq!(
                ocean.region_random.next_long(),
                expected_region_random.next_long()
            );
        }
        assert!(
            batch
                .structure_data(target)?
                .get("starts")
                .and_then(|tag| tag.get("example:ruin"))
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn fresh_structure_batch_decorates_and_retains_buried_treasure_start() {
        use native_resources::{
            carver::tags::CarverBlockTags, dimension_lighting::GeneratedDimensionLighting,
            structure_biomes::StructureBiomes, structure_placement::StructureSetCache,
        };
        use native_world::loaded::{BlockState, ChunkPos};
        struct TreasureData;
        impl ResourceProvider for TreasureData {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                let value = match path {
                    "data/example/worldgen/structure/treasure.json" => Some(
                        json!({"type":"minecraft:buried_treasure","biomes":["minecraft:plains"],"step":"surface_structures"}),
                    ),
                    "data/example/worldgen/structure_set/treasure.json" => Some(
                        json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:treasure","weight":1}]}),
                    ),
                    "data/minecraft/worldgen/biome/plains.json" => Some(
                        json!({"has_precipitation":true,"temperature":0.8,"carvers":[],"features":[]}),
                    ),
                    "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                    | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json" => {
                        Some(
                            json!({"values":["minecraft:stone","minecraft:dirt","minecraft:sand","minecraft:chest"]}),
                        )
                    }
                    _ => None,
                };
                if let Some(value) = value {
                    Ok(Some(serde_json::to_vec(&value)?))
                } else {
                    Data.read_data(path)
                }
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                if folder == "worldgen/structure" {
                    Ok(vec![ResourceId::parse("example:treasure")?])
                } else {
                    Data.list_data(folder)
                }
            }
        }
        let mut data = TreasureData;
        let mut config = definition();
        config["settings"]["noise"]["height"] = json!(96);
        config["settings"]["material_rule"] =
            json!({"type":"block","result_state":"minecraft:stone"});
        config["settings"]["noise_router"]["final_density"] = json!({"type":"gradient","axis":"y","from_coordinate":0,"to_coordinate":96,"from_value":1,"to_value":-1});
        let (generator, terrain_generator) =
            TerrainGenerator::paired_with_structure_context(&mut data, &config, 42, 0, 96).unwrap();
        let structure = ResourceId::parse("example:treasure").unwrap();
        let set = ResourceId::parse("example:treasure").unwrap();
        let [x, z] = StructureSetCache::default()
            .load(&mut data, &set)
            .unwrap()
            .placement
            .potential_chunk(42, [0, 0]);
        let target = ChunkPos { x, z };
        let rules = StructureBiomes::load(&mut data, [structure.clone()]).unwrap();
        let mut structures =
            structure_batch::StructureGenerationBatch::new(generator, rules, vec![set]).unwrap();
        let preparation = structure_batch::StructurePreparationPlan::new([(
            target,
            schedule::GenerationStage::Features,
        )])
        .unwrap();
        preparation.request_structures(&mut structures).unwrap();
        while structures
            .step(&mut data, &mut |value| {
                let name = value.as_str().unwrap();
                Ok(BlockHeightFlags {
                    is_air: name == "minecraft:air",
                    blocks_motion: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                    blocks_motion_no_leaves: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                    has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                })
            })
            .unwrap()
            .is_some()
        {}
        let blocks: BTreeSet<_> = [
            "air", "cave_air", "void_air", "bedrock", "stone", "dirt", "water", "lava", "sand",
            "chest",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let tags = CarverBlockTags::load(&mut data, &blocks).unwrap();
        let unrelated =
            TerrainGenerator::with_structure_context(&mut data, &config, 42, 0, 96).unwrap();
        let other_rules = StructureBiomes::load(&mut data, [structure.clone()]).unwrap();
        let other_generator =
            TerrainGenerator::with_structure_context(&mut data, &config, 42, 0, 96).unwrap();
        let other =
            structure_batch::StructureGenerationBatch::new(other_generator, other_rules, vec![])
                .unwrap();
        let other_tags = CarverBlockTags::load(&mut data, &blocks).unwrap();
        assert!(
            preparation
                .into_expandable_terrain_batch(other, unrelated, other_tags, "minecraft:overworld")
                .is_err()
        );
        let mut batch = preparation
            .into_expandable_terrain_batch(
                structures,
                terrain_generator,
                tags,
                "minecraft:overworld",
            )
            .unwrap();
        assert_eq!(
            batch.structure_starts(target).unwrap()[&structure]
                .bounds
                .min[1],
            90
        );
        let lighting = GeneratedDimensionLighting {
            dimension: ResourceId::parse("minecraft:overworld").unwrap(),
            dimension_type: None,
            inline_dimension_type: None,
            min_y: 0,
            height: 96,
            has_skylight: true,
            ambient_light: Some(0.0),
        };
        batch
            .enable_decoration(&mut data, &BTreeSet::new(), blocks, &lighting)
            .unwrap();
        batch.request_features(target).unwrap();
        while batch
            .step(
                &mut data,
                &mut |value| {
                    let name = value.as_str().unwrap();
                    Ok(CarverBlockState {
                        is_air: name == "minecraft:air",
                        has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                    })
                },
                &mut |value| {
                    Ok(BlockState {
                        name: value.as_str().unwrap().into(),
                        properties: BTreeMap::new(),
                    })
                },
            )
            .unwrap()
            .is_some()
        {}
        let start = &batch.structure_starts(target).unwrap()[&structure];
        assert_ne!(start.bounds.min[1], 90);
        assert_eq!(
            batch
                .snapshot()
                .unwrap()
                .block(
                    start.bounds.min[0],
                    start.bounds.min[1],
                    start.bounds.min[2]
                )
                .unwrap()
                .name,
            "minecraft:chest"
        );
        let data = batch.structure_data(target).unwrap();
        let start_tag = data.get("starts").unwrap().get("example:treasure").unwrap();
        let children = match start_tag.get("Children").unwrap() {
            native_persistence::nbt::Tag::List { values, .. } => values,
            _ => panic!("structure children are not a list"),
        };
        assert_eq!(
            children[0].get("BB"),
            Some(&native_persistence::nbt::Tag::IntArray(
                start
                    .bounds
                    .min
                    .into_iter()
                    .chain(start.bounds.max)
                    .collect()
            ))
        );
        let next = ChunkPos {
            x: target.x + 3,
            z: target.z,
        };
        let expansion = structure_batch::StructurePreparationPlan::new([(
            next,
            schedule::GenerationStage::Features,
        )])
        .unwrap();
        let old_world = batch.snapshot().unwrap();
        assert!(batch.request_features(next).is_err());
        assert!(batch.finish_structure_expansion(&expansion).is_err());
        assert_eq!(batch.structure_data(target).unwrap(), data);
        batch.request_structure_expansion(&expansion).unwrap();
        assert!(batch.request_features(target).is_err());
        while batch
            .step_structure_expansion(&mut TreasureData, &mut |value| {
                let name = value.as_str().unwrap();
                Ok(BlockHeightFlags {
                    is_air: name == "minecraft:air",
                    blocks_motion: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                    blocks_motion_no_leaves: matches!(name, "minecraft:stone" | "minecraft:dirt"),
                    has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                })
            })
            .unwrap()
            .is_some()
        {}
        batch.finish_structure_expansion(&expansion).unwrap();
        assert_eq!(batch.structure_data(target).unwrap(), data);
        assert!(Arc::ptr_eq(&batch.snapshot().unwrap(), &old_world));
        batch.request_features(next).unwrap();
        while batch
            .step(
                &mut TreasureData,
                &mut |value| {
                    let name = value.as_str().unwrap();
                    Ok(CarverBlockState {
                        is_air: name == "minecraft:air",
                        has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                    })
                },
                &mut |value| {
                    Ok(BlockState {
                        name: value.as_str().unwrap().into(),
                        properties: BTreeMap::new(),
                    })
                },
            )
            .unwrap()
            .is_some()
        {}
        assert_eq!(batch.structure_data(target).unwrap(), data);
        let new_world = batch.snapshot().unwrap();
        for y in 0..96 {
            for z in 0..16 {
                for x in 0..16 {
                    let (x, z) = (target.x * 16 + x, target.z * 16 + z);
                    assert_eq!(old_world.block(x, y, z), new_world.block(x, y, z));
                }
            }
        }
        assert!(batch.into_parts().is_err());
    }

    #[test]
    fn simple_structure_set_uses_base_noise_and_fixed_biome() {
        use native_core::beardifier::Beardifier;
        use native_resources::{
            structure_biomes::StructureBiomes,
            structure_placement::{StructureSetCache, StructureSetStart},
        };
        use native_world::loaded::ChunkPos;
        struct StructureData(BTreeMap<String, Vec<u8>>);
        impl ResourceProvider for StructureData {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if let Some(value) = self.0.get(path) {
                    Ok(Some(value.clone()))
                } else if path.starts_with("data/minecraft/structure/underwater_ruin/")
                    || path.starts_with("data/minecraft/structure/shipwreck/")
                {
                    Ok(self.0.get("ruin-template").cloned())
                } else {
                    Data.read_data(path)
                }
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                if folder == "worldgen/structure" {
                    Ok(vec![
                        ResourceId::parse("example:pyramid")?,
                        ResourceId::parse("example:absent")?,
                    ])
                } else if folder == "worldgen/structure_set" {
                    Ok(vec![
                        ResourceId::parse("example:sparse")?,
                        ResourceId::parse("example:pyramid")?,
                    ])
                } else {
                    Data.list_data(folder)
                }
            }
        }
        let mut data=StructureData(BTreeMap::from([
            ("data/example/worldgen/structure/pyramid.json".into(),serde_json::to_vec(&json!({"type":"minecraft:desert_pyramid","biomes":["minecraft:plains"],"step":"surface_structures","terrain_adaptation":"bury"})).unwrap()),
            ("data/example/worldgen/structure/absent.json".into(),serde_json::to_vec(&json!({"type":"minecraft:desert_pyramid","biomes":["minecraft:plains"],"step":"surface_structures"})).unwrap()),
            ("data/example/worldgen/structure_set/pyramid.json".into(),serde_json::to_vec(&json!({"placement":{"type":"minecraft:random_spread","spacing":1,"separation":0,"salt":0},"structures":[{"structure":"example:pyramid","weight":1}]})).unwrap()),
        ]));
        let mut generator =
            TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16).unwrap();
        let structure_id = ResourceId::parse("example:pyramid").unwrap();
        let rules = StructureBiomes::load(&mut data, [structure_id.clone()]).unwrap();
        let set_id = ResourceId::parse("example:pyramid").unwrap();
        let mut cache = StructureSetCache::default();
        let mut evaluator = DensityEvaluator::default();
        let classify = |v: &Value| -> Result<BlockHeightFlags> {
            let id = v.as_str().unwrap();
            Ok(BlockHeightFlags {
                is_air: id == "minecraft:air",
                blocks_motion: id == "minecraft:stone",
                blocks_motion_no_leaves: id == "minecraft:stone",
                has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
            })
        };
        let result = generator
            .try_generate_simple_structure_set(
                &mut data,
                &mut evaluator,
                &mut cache,
                &rules,
                &set_id,
                [0, 0],
                |_| Ok(false),
                classify,
            )
            .unwrap();
        let StructureSetStart::Generated { structure, start } = result else {
            panic!("expected generated structure")
        };
        assert_eq!(structure, structure_id);
        assert_eq!(start.generation_point, [8, 15, 8]);
        let adjustment = Beardifier::for_chunk([0, 0], &[start.terrain_piece()]).unwrap();
        assert!(adjustment.affected_bounds().is_some());
        let existing = generator
            .try_generate_simple_structure_set(
                &mut data,
                &mut evaluator,
                &mut cache,
                &rules,
                &set_id,
                [0, 0],
                |_| Ok(true),
                |_| panic!("existing start must not classify blocks"),
            )
            .unwrap();
        assert!(matches!(existing, StructureSetStart::Existing));

        // An eligible template-based structure must still stop generation
        // until its pieces are supported, even when its center check passes.
        let path = "data/example/worldgen/structure/pyramid.json";
        let original = data.0.get(path).unwrap().clone();
        for definition in [
            json!({"type":"minecraft:shipwreck","biomes":["minecraft:plains"],"is_beached":true}),
            json!({"type":"minecraft:igloo","biomes":["minecraft:plains"]}),
            json!({"type":"minecraft:ocean_ruin","biomes":["minecraft:plains"],"biome_temp":"warm","large_probability":0.3,"cluster_probability":0.9}),
            json!({"type":"minecraft:ocean_monument","biomes":["minecraft:plains"]}),
            json!({"type":"minecraft:woodland_mansion","biomes":["minecraft:plains"]}),
        ] {
            data.0
                .insert(path.into(), serde_json::to_vec(&definition).unwrap());
            let error = generator
                .try_generate_simple_structure_set(
                    &mut data,
                    &mut evaluator,
                    &mut cache,
                    &rules,
                    &set_id,
                    [0, 0],
                    |_| Ok(false),
                    classify,
                )
                .err()
                .expect("eligible unsupported structure must fail");
            assert!(format!("{error:#}").contains("unsupported simple structure"));
        }
        // A generated mineshaft is retained as an intermediate start.
        for variant in ["normal", "mesa"] {
            let definition = json!({"type":"minecraft:mineshaft","biomes":["minecraft:plains"],"mineshaft_type":variant,"step":"underground_structures","terrain_adaptation":"beard_thin"});
            data.0
                .insert(path.into(), serde_json::to_vec(&definition).unwrap());
            let outcome = generator
                .try_generate_supported_structure_set(
                    &mut data,
                    &mut evaluator,
                    &mut cache,
                    &rules,
                    &set_id,
                    [0, 0],
                    |_| Ok(false),
                    classify,
                )
                .unwrap();
            let StructureSetStart::Generated {
                structure,
                start: PreparedStructureStart::Mineshaft(start),
            } = outcome
            else {
                panic!("expected mineshaft start")
            };
            assert_eq!(structure, structure_id);
            assert!(!start.pieces.is_empty());
            assert!(start.reference_bounds(structure).is_ok());
        }
        {
            let sparse = ResourceId::parse("example:mine_sparse").unwrap();
            data.0.insert("data/example/worldgen/structure_set/mine_sparse.json".into(), serde_json::to_vec(&json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:pyramid","weight":1}]})).unwrap());
            let [x, z] = StructureSetCache::default()
                .load(&mut data, &sparse)
                .unwrap()
                .placement
                .potential_chunk(42, [0, 0]);
            let target = ChunkPos { x, z };
            let batch_generator =
                TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16)
                    .unwrap();
            let batch_rules = StructureBiomes::load(&mut data, [structure_id.clone()]).unwrap();
            let mut batch = structure_batch::StructureGenerationBatch::new(
                batch_generator,
                batch_rules,
                vec![sparse],
            )
            .unwrap();
            assert!(batch.capture_starts(target).is_err());
            batch.request_references(target).unwrap();
            while batch
                .step(&mut data, &mut |v| classify(v))
                .unwrap()
                .is_some()
            {}
            assert!(batch.is_complete());
            assert!(batch.starts(target).is_none());
            let start = &batch.mineshaft_starts(target).unwrap()[&structure_id];
            assert!(!start.pieces.is_empty());
            let captured = batch.capture_starts(target).unwrap();
            assert_eq!(captured.position(), target);
            assert!(matches!(
                captured.starts()[&structure_id],
                PreparedStructureStart::Mineshaft(_)
            ));
            let pieces = captured.terrain_pieces(&structure_id).unwrap();
            assert_eq!(pieces.len(), start.pieces.len());
            for (captured_piece, source_piece) in pieces.iter().zip(&start.pieces) {
                assert_eq!(captured_piece.bounds, source_piece.piece.bounds);
                assert_eq!(captured_piece.adjustment, start.terrain_adjustment);
            }
            assert!(
                captured
                    .terrain_pieces(&ResourceId::parse("example:missing").unwrap())
                    .is_err()
            );
            let packed = (target.x as u32 as u64 | ((target.z as u32 as u64) << 32)) as i64;
            assert!(batch.references(target).unwrap()[&structure_id].contains(&packed));
            let order = batch
                .unambiguous_terrain_start_order(target)
                .unwrap()
                .unwrap();
            assert!(order.contains(&(structure_id.clone(), target)));
            let actual = batch.beardifier_for_chunk(target, &order).unwrap();
            assert!(actual.affected_bounds().is_some());
            let mut pieces = Vec::new();
            for (id, source) in &order {
                let start = &batch.mineshaft_starts(*source).unwrap()[id];
                pieces.extend(start.pieces.iter().map(|piece| {
                    native_core::beardifier::StructurePiece {
                        bounds: piece.piece.bounds,
                        adjustment: start.terrain_adjustment,
                        ground_delta: 0,
                        projection: native_core::beardifier::PieceProjection::NonPool,
                        junctions: vec![],
                    }
                }));
            }
            let expected = Beardifier::for_chunk([target.x, target.z], &pieces).unwrap();
            for y in [-32, 0, 32, 64] {
                for dx in [0, 8, 15] {
                    for dz in [0, 8, 15] {
                        let x = target.x * 16 + dx;
                        let z = target.z * 16 + dz;
                        assert_eq!(
                            actual.sample(x, y, z).to_bits(),
                            expected.sample(x, y, z).to_bits()
                        );
                    }
                }
            }
            let schedule =
                native_resources::structure_decoration::StructureDecorationSchedule::load(
                    &mut data,
                )
                .unwrap();
            let mixed = batch.mixed_decoration_plan(target, &schedule).unwrap();
            let entry = mixed
                .iter()
                .find(|entry| entry.entry.id == structure_id)
                .unwrap();
            let scheduled: Vec<_> = entry
                .starts
                .iter()
                .map(|start| {
                    assert!(matches!(
                        start,
                        structure_batch::PlannedStructureStart::Mineshaft(_)
                    ));
                    let [x, z] = start.chunk();
                    (x as u32 as u64 | ((z as u32 as u64) << 32)) as i64
                })
                .collect();
            assert_eq!(
                scheduled,
                batch.reference_order(target, &structure_id).unwrap()
            );
            assert!(batch.decoration_plan(target, &schedule).is_err());
            let plan = structure_batch::StructurePreparationPlan::new([(
                target,
                schedule::GenerationStage::StructureReferences,
            )])
            .unwrap();
            let added = batch.prepare_additional_stages(&plan, None).unwrap();
            assert_eq!(
                added.mineshafts[&target][&structure_id].pieces.len(),
                start.pieces.len()
            );
            assert!(added.has_mineshaft_reference(target).unwrap());
            let planned = added.mixed_decoration_plan(target, &schedule).unwrap();
            assert!(
                planned
                    .iter()
                    .any(|entry| entry.starts.iter().any(|start| matches!(
                        start,
                        structure_batch::PlannedStructureStart::Mineshaft(_)
                    )))
            );
            assert!(added.mixed_commit_keys(&planned, false).is_ok());
            let (_, transferred) = batch
                .into_terrain_stages(BTreeMap::from([(target, order)]))
                .unwrap();
            assert!(
                !transferred.mineshafts[&target][&structure_id]
                    .pieces
                    .is_empty()
            );
            assert!(
                transferred
                    .mixed_decoration_plan(target, &schedule)
                    .unwrap()
                    .iter()
                    .any(|entry| entry.starts.iter().any(|start| matches!(
                        start,
                        structure_batch::PlannedStructureStart::Mineshaft(_)
                    )))
            );
        }
        // The generalized start path can retain a multi-piece ruin without
        // changing the simple-only scheduler's conservative behavior.
        {
            use flate2::{Compression, write::GzEncoder};
            use native_persistence::nbt::{self, NamedTag, Tag, TagType};
            use std::io::Write;
            let list = |element_type, values| Tag::List {
                element_type,
                values,
            };
            let template = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    (
                        "size".into(),
                        list(TagType::Int, vec![Tag::Int(2), Tag::Int(3), Tag::Int(4)]),
                    ),
                    (
                        "palette".into(),
                        list(TagType::Compound, vec![Tag::Compound(vec![])]),
                    ),
                    ("blocks".into(), list(TagType::Compound, vec![])),
                    ("entities".into(), list(TagType::Compound, vec![])),
                ]),
            };
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&nbt::write(&template).unwrap()).unwrap();
            data.0
                .insert("ruin-template".into(), encoder.finish().unwrap());
            for beached in [false, true] {
                let shipwreck = json!({"type":"minecraft:shipwreck","biomes":["minecraft:plains"],"step":"surface_structures","is_beached":beached,"terrain_adaptation":"bury"});
                data.0
                    .insert(path.into(), serde_json::to_vec(&shipwreck).unwrap());
                let result = generator
                    .try_generate_shipwreck_structure_set(
                        &mut data,
                        &mut evaluator,
                        &mut cache,
                        &rules,
                        &set_id,
                        [0, 0],
                        |_| Ok(false),
                        classify,
                    )
                    .unwrap();
                let StructureSetStart::Generated { structure, start } = result else {
                    panic!("expected shipwreck start")
                };
                assert_eq!(structure, structure_id);
                assert_eq!(start.generation_point, [8, 15, 8]);
                assert_eq!(
                    start.piece,
                    native_resources::shipwreck::select_for_chunk(42, [0, 0], beached).unwrap()
                );
                assert!(!start.height_adjusted);
                assert_eq!(start.template.data_version, Some(5023));
                let reference = start.reference_bounds(structure).unwrap().bounds;
                assert_eq!(
                    reference.min,
                    start.bounds.min.map(|coordinate| coordinate - 12)
                );
                assert_eq!(
                    reference.max,
                    start.bounds.max.map(|coordinate| coordinate + 12)
                );
                let existing = generator
                    .try_generate_shipwreck_structure_set(
                        &mut data,
                        &mut evaluator,
                        &mut cache,
                        &rules,
                        &set_id,
                        [0, 0],
                        |_| Ok(true),
                        |_| panic!("existing start must not classify blocks"),
                    )
                    .unwrap();
                assert!(matches!(existing, StructureSetStart::Existing));

                let sparse = ResourceId::parse("example:shipwreck_sparse").unwrap();
                data.0.insert(
                    "data/example/worldgen/structure_set/shipwreck_sparse.json".into(),
                    serde_json::to_vec(&json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:pyramid","weight":1}]})).unwrap(),
                );
                let [x, z] = StructureSetCache::default()
                    .load(&mut data, &sparse)
                    .unwrap()
                    .placement
                    .potential_chunk(42, [0, 0]);
                let target = ChunkPos { x, z };
                let batch_generator =
                    TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16)
                        .unwrap();
                let batch_rules = StructureBiomes::load(&mut data, [structure_id.clone()]).unwrap();
                let mut batch = structure_batch::StructureGenerationBatch::new(
                    batch_generator,
                    batch_rules,
                    vec![sparse],
                )
                .unwrap();
                batch.request_references(target).unwrap();
                while batch
                    .step(&mut data, &mut |v| classify(v))
                    .unwrap()
                    .is_some()
                {}
                assert!(batch.is_complete());
                assert!(batch.starts(target).is_none());
                let generated = &batch.shipwreck_starts(target).unwrap()[&structure_id];
                assert_eq!(generated.piece.beached, beached);
                assert_eq!(
                    generated.piece,
                    native_resources::shipwreck::select_for_chunk(42, [x, z], beached).unwrap()
                );
                let packed = (x as u32 as u64 | ((z as u32 as u64) << 32)) as i64;
                assert!(batch.references(target).unwrap()[&structure_id].contains(&packed));
                let order = batch
                    .unambiguous_terrain_start_order(target)
                    .unwrap()
                    .unwrap();
                assert!(order.contains(&(structure_id.clone(), target)));
                assert!(batch.beardifier_for_chunk(target, &order).is_ok());
                let saved = generated.saved_piece_tag().unwrap();
                let plan = structure_batch::StructurePreparationPlan::new([(
                    target,
                    schedule::GenerationStage::StructureReferences,
                )])
                .unwrap();
                let additional = batch.prepare_additional_stages(&plan, None).unwrap();
                assert_eq!(
                    additional.shipwreck_starts[&target][&structure_id]
                        .saved_piece_tag()
                        .unwrap(),
                    saved
                );
                assert!(additional.ensure_no_shipwreck_references(target).is_err());
                let (_, stages) = batch
                    .into_terrain_stages(BTreeMap::from([(target, order)]))
                    .unwrap();
                let transferred = &stages.shipwreck_starts[&target][&structure_id];
                assert_eq!(transferred.saved_piece_tag().unwrap(), saved);
                assert!(stages.ensure_no_shipwreck_references(target).is_err());
            }
            let ruin = json!({"type":"minecraft:ocean_ruin","biomes":["minecraft:plains"],"step":"surface_structures","biome_temp":"cold","large_probability":1.0,"cluster_probability":1.0,"terrain_adaptation":"beard_thin"});
            data.0
                .insert(path.into(), serde_json::to_vec(&ruin).unwrap());
            let result = generator
                .try_generate_supported_structure_set(
                    &mut data,
                    &mut evaluator,
                    &mut cache,
                    &rules,
                    &set_id,
                    [0, 0],
                    |_| Ok(false),
                    classify,
                )
                .unwrap();
            let StructureSetStart::Generated {
                structure,
                start: PreparedStructureStart::OceanRuin(start),
            } = result
            else {
                panic!("expected a multi-piece ocean ruin")
            };
            assert_eq!(structure, structure_id);
            assert_eq!(start.generation_point, [8, 15, 8]);
            assert!(start.pieces.len() > 1);
            assert!(start.reference_bounds(structure).is_ok());

            let sparse_id = ResourceId::parse("example:ruin_sparse").unwrap();
            data.0.insert(
                "data/example/worldgen/structure_set/ruin_sparse.json".into(),
                serde_json::to_vec(&json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:pyramid","weight":1}]})).unwrap(),
            );
            let [x, z] = StructureSetCache::default()
                .load(&mut data, &sparse_id)
                .unwrap()
                .placement
                .potential_chunk(42, [0, 0]);
            let target = ChunkPos { x, z };
            let batch_generator =
                TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16)
                    .unwrap();
            let batch_rules = StructureBiomes::load(&mut data, [structure_id.clone()]).unwrap();
            let mut batch = structure_batch::StructureGenerationBatch::new(
                batch_generator,
                batch_rules,
                vec![sparse_id],
            )
            .unwrap();
            batch.request_starts(target).unwrap();
            assert!(
                batch
                    .step(&mut data, &mut |v| classify(v))
                    .unwrap()
                    .is_some()
            );
            assert!(batch.is_complete());
            assert!(batch.starts(target).is_none());
            let scheduled = &batch.ocean_ruin_starts(target).unwrap()[&structure_id];
            assert!(scheduled.pieces.len() > 1);
            let piece_count = scheduled.pieces.len();
            let captured = batch.capture_starts(target).unwrap();
            assert!(matches!(
                captured.starts()[&structure_id],
                PreparedStructureStart::OceanRuin(_)
            ));
            assert_eq!(captured.reference_bounds().len(), 1);
            assert_eq!(captured.reference_bounds()[0].structure, structure_id);
            let pieces = captured.terrain_pieces(&structure_id).unwrap();
            assert_eq!(pieces.len(), piece_count);
            for (captured_piece, source_piece) in pieces.iter().zip(&scheduled.pieces) {
                assert_eq!(captured_piece.bounds, source_piece.bounds);
            }
            batch.request_references(target).unwrap();
            while batch
                .step(&mut data, &mut |v| classify(v))
                .unwrap()
                .is_some()
            {}
            let empty = (-8..=8)
                .flat_map(|dx| {
                    (-8..=8).map(move |dz| ChunkPos {
                        x: target.x + dx,
                        z: target.z + dz,
                    })
                })
                .filter_map(|pos| batch.capture_starts(pos).ok())
                .find(|starts| starts.starts().is_empty())
                .expect("expected an empty completed start stage");
            assert!(empty.reference_bounds().is_empty());
            let packed =
                i64::from((target.x as u32 as u64 | ((target.z as u32 as u64) << 32)) as i64);
            assert!(batch.references(target).unwrap()[&structure_id].contains(&packed));
            let decoration_schedule =
                native_resources::structure_decoration::StructureDecorationSchedule::load(
                    &mut data,
                )
                .unwrap();
            let mixed = batch
                .mixed_decoration_plan(target, &decoration_schedule)
                .unwrap();
            assert_eq!(mixed.len(), 1);
            assert_eq!(mixed[0].entry.id, structure_id);
            assert_eq!(mixed[0].entry.index, 1);
            let planned_chunks: Vec<_> = mixed[0]
                .starts
                .iter()
                .map(|start| {
                    assert!(matches!(
                        start,
                        structure_batch::PlannedStructureStart::OceanRuin(_)
                    ));
                    let [x, z] = start.chunk();
                    (x as u32 as u64 | ((z as u32 as u64) << 32)) as i64
                })
                .collect();
            assert_eq!(
                planned_chunks,
                batch.reference_order(target, &structure_id).unwrap()
            );
            assert!(batch.decoration_plan(target, &decoration_schedule).is_err());
            let order = batch
                .unambiguous_terrain_start_order(target)
                .unwrap()
                .unwrap();
            assert!(order.contains(&(structure_id.clone(), target)));
            assert!(
                batch
                    .beardifier_for_chunk(target, &order)
                    .unwrap()
                    .affected_bounds()
                    .is_some()
            );
            let plan = structure_batch::StructurePreparationPlan::new([(
                target,
                schedule::GenerationStage::StructureReferences,
            )])
            .unwrap();
            let mut added = batch.prepare_additional_stages(&plan, None).unwrap();
            assert_eq!(
                added.ocean_starts[&target][&structure_id].pieces.len(),
                piece_count
            );
            assert!(added.references[&target].membership()[&structure_id].contains(&packed));
            let mixed = added
                .mixed_decoration_plan(target, &decoration_schedule)
                .unwrap();
            let keys = added.mixed_commit_keys(&mixed, false).unwrap();
            let mut updated: Vec<Vec<_>> = mixed
                .iter()
                .map(|entry| {
                    entry
                        .starts
                        .iter()
                        .map(|start| match start {
                            structure_batch::PlannedStructureStart::Simple(start) => {
                                PreparedStructureStart::Simple((*start).clone())
                            }
                            structure_batch::PlannedStructureStart::OceanRuin(start) => {
                                PreparedStructureStart::OceanRuin((*start).clone())
                            }
                            structure_batch::PlannedStructureStart::Mineshaft(start) => {
                                PreparedStructureStart::Mineshaft((*start).clone())
                            }
                            structure_batch::PlannedStructureStart::Jigsaw(start) => {
                                PreparedStructureStart::Jigsaw((*start).clone())
                            }
                            structure_batch::PlannedStructureStart::RuinedPortal(start) => {
                                PreparedStructureStart::RuinedPortal((*start).clone())
                            }
                            structure_batch::PlannedStructureStart::Shipwreck(start) => {
                                PreparedStructureStart::Shipwreck((*start).clone())
                            }
                        })
                        .collect()
                })
                .collect();
            let PreparedStructureStart::OceanRuin(first) = &mut updated[0][0] else {
                panic!("missing ocean ruin")
            };
            first.pieces[0].selection.position[1] -= 12;
            first.pieces[0].bounds.min[1] -= 12;
            first.pieces[0].bounds.max[1] -= 12;
            let next_y = first.pieces[0].selection.position[1];
            drop(mixed);
            added.commit_mixed_starts(keys, updated, BTreeMap::new());
            let mixed = added
                .mixed_decoration_plan(target, &decoration_schedule)
                .unwrap();
            assert!(
                matches!(mixed[0].starts[0], structure_batch::PlannedStructureStart::OceanRuin(start) if start.pieces[0].selection.position[1] == next_y)
            );
            drop(mixed);
            let (_, transferred) = batch
                .into_terrain_stages(BTreeMap::from([(target, order)]))
                .unwrap();
            assert_eq!(
                transferred.ocean_starts[&target][&structure_id]
                    .pieces
                    .len(),
                piece_count
            );
            assert!(transferred.terrain[&target].affected_bounds().is_some());
            data.0.remove("ruin-template");
            assert!(
                generator
                    .try_generate_supported_structure_set(
                        &mut data,
                        &mut evaluator,
                        &mut cache,
                        &rules,
                        &set_id,
                        [0, 0],
                        |_| Ok(false),
                        classify,
                    )
                    .is_err()
            );
        }
        data.0.insert(path.into(), original);

        // Exercise the same generator through the actual stage planner. A
        // sparse set keeps this fixture fast while still producing a start.
        data.0.insert(
            "data/example/worldgen/structure_set/sparse.json".into(),
            serde_json::to_vec(&json!({"placement":{"type":"minecraft:random_spread","spacing":32,"separation":0,"salt":0},"structures":[{"structure":"example:pyramid","weight":1}]})).unwrap(),
        );
        let selected_generator =
            TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16).unwrap();
        let automatic_generator =
            TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16).unwrap();
        let automatic = structure_batch::StructureGenerationBatch::from_registry(
            automatic_generator,
            &mut data,
        )
        .unwrap();
        assert_eq!(
            automatic.structure_sets(),
            &[
                ResourceId::parse("example:pyramid").unwrap(),
                ResourceId::parse("example:sparse").unwrap()
            ]
        );
        let order = vec![
            ResourceId::parse("example:sparse").unwrap(),
            ResourceId::parse("example:pyramid").unwrap(),
        ];
        let selected = structure_batch::StructureGenerationBatch::from_registry_order(
            selected_generator,
            &mut data,
            order.clone(),
        )
        .unwrap();
        assert_eq!(selected.structure_sets(), order);
        let incomplete_generator =
            TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16).unwrap();
        assert!(
            structure_batch::StructureGenerationBatch::from_registry_order(
                incomplete_generator,
                &mut data,
                vec![order[0].clone()]
            )
            .is_err()
        );
        let duplicate_generator =
            TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16).unwrap();
        assert!(
            structure_batch::StructureGenerationBatch::from_registry_order(
                duplicate_generator,
                &mut data,
                vec![order[0].clone(), order[0].clone()]
            )
            .is_err()
        );
        let sparse = ResourceId::parse("example:sparse").unwrap();
        let [x, z] = cache
            .load(&mut data, &sparse)
            .unwrap()
            .placement
            .potential_chunk(42, [0, 0]);
        let target = ChunkPos { x, z };
        let mut neighborhood = generator.biome_neighborhood().unwrap();
        for dz in -1..=1 {
            for dx in -1..=1 {
                neighborhood
                    .insert(Arc::new(
                        generator
                            .generate_biomes([x + dx, z + dz], &mut evaluator)
                            .unwrap(),
                    ))
                    .unwrap();
            }
        }
        let mut batch =
            super::structure_batch::StructureGenerationBatch::new(generator, rules, vec![sparse])
                .unwrap();
        batch.request_references(target).unwrap();
        assert!(batch.references(target).is_none());
        let mut operations = 0;
        while batch
            .step(&mut data, &mut |v| {
                let id = v.as_str().unwrap();
                Ok(BlockHeightFlags {
                    is_air: id == "minecraft:air",
                    blocks_motion: id == "minecraft:stone",
                    blocks_motion_no_leaves: id == "minecraft:stone",
                    has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
                })
            })
            .unwrap()
            .is_some()
        {
            operations += 1;
        }
        assert_eq!(operations, 290);
        assert!(batch.is_complete());
        assert!(batch.starts(target).unwrap().contains_key(&structure_id));
        let decoration_schedule =
            native_resources::structure_decoration::StructureDecorationSchedule::load(&mut data)
                .unwrap();
        let plan = batch.decoration_plan(target, &decoration_schedule).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(
            (&plan[0].entry.id, plan[0].entry.step, plan[0].entry.index),
            (&structure_id, 4, 1)
        );
        let source_order: Vec<_> = plan[0].starts.iter().map(|start| start.chunk).collect();
        let expected_source_order: Vec<_> = batch
            .reference_order(target, &structure_id)
            .unwrap()
            .iter()
            .map(|&packed| {
                let bits = packed as u64;
                [bits as u32 as i32, (bits >> 32) as u32 as i32]
            })
            .collect();
        assert_eq!(source_order, expected_source_order);
        let packed = ((z as u32 as u64) << 32 | x as u32 as u64) as i64;
        assert!(batch.references(target).unwrap()[&structure_id].contains(&packed));
        assert!(
            batch
                .reference_order(target, &structure_id)
                .unwrap()
                .contains(&packed)
        );
        assert_eq!(
            batch
                .reference_order(target, &structure_id)
                .unwrap()
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            batch.references(target).unwrap()[&structure_id],
        );
        let order: Vec<_> = batch
            .terrain_start_keys(target)
            .unwrap()
            .into_iter()
            .collect();
        assert!(order.contains(&(structure_id.clone(), target)));
        let java_order = batch
            .terrain_start_order(target, std::slice::from_ref(&structure_id))
            .unwrap();
        assert_eq!(
            batch.unambiguous_terrain_start_order(target).unwrap(),
            Some(java_order.clone())
        );
        assert_eq!(
            batch.unambiguous_terrain_orders([target]).unwrap()[&target],
            java_order
        );
        assert!(batch.unambiguous_terrain_orders([target, target]).is_err());
        assert_eq!(
            batch
                .terrain_start_order_with_identity_hashes(
                    target,
                    &BTreeMap::from([(structure_id.clone(), 1234)])
                )
                .unwrap(),
            java_order,
        );
        assert!(
            batch
                .terrain_start_order_with_identity_hashes(target, &BTreeMap::new())
                .is_err()
        );
        assert_eq!(
            java_order
                .iter()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            order.iter().cloned().collect()
        );
        assert!(batch.terrain_start_order(target, &[]).is_err());
        assert!(
            batch
                .terrain_start_order(target, &[structure_id.clone(), structure_id.clone()])
                .is_err()
        );
        assert!(batch.beardifier_for_chunk(target, &java_order).is_ok());
        assert!(batch.beardifier_for_chunk(target, &[]).is_err());
        let mut duplicates = order.clone();
        duplicates.push(order[0].clone());
        assert!(batch.beardifier_for_chunk(target, &duplicates).is_err());
        let context = batch.beardifier_for_chunk(target, &order).unwrap();
        assert!(context.sample(x * 16, 64, z * 16) > 0.0);
        let registry = ["air", "stone", "water", "lava", "dirt"]
            .into_iter()
            .map(|s| format!("minecraft:{s}"))
            .collect();
        let tags =
            native_resources::carver::tags::CarverBlockTags::load(&mut data, &registry).unwrap();
        let classify = |v: &Value| {
            Ok(CarverBlockState {
                is_air: v.as_str() == Some("minecraft:air"),
                has_fluid: matches!(v.as_str(), Some("minecraft:water" | "minecraft:lava")),
            })
        };
        let mut direct =
            TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16).unwrap();
        let expected = direct
            .generate_carved_surface_with_structure_context(
                &mut data,
                &mut DensityEvaluator::default(),
                &mut CarverCache::default(),
                [x, z],
                &neighborhood,
                &tags,
                context,
                classify,
            )
            .unwrap();
        let actual = batch
            .generate_carved_surface(
                &mut data,
                target,
                &neighborhood,
                &tags,
                &mut CarverCache::default(),
                &order,
                classify,
            )
            .unwrap();
        assert_eq!(actual.states, expected.states);
        assert_eq!(actual.fluid_updates, expected.fluid_updates);

        // The regular generation schedule also requires starts around each
        // neighboring biome chunk, so prepare all nine reference stages.
        for dz in -1..=1 {
            for dx in -1..=1 {
                if dx != 0 || dz != 0 {
                    batch
                        .request_references(ChunkPos {
                            x: x + dx,
                            z: z + dz,
                        })
                        .unwrap();
                }
            }
        }
        while batch
            .step(&mut data, &mut |v| {
                let id = v.as_str().unwrap();
                Ok(BlockHeightFlags {
                    is_air: id == "minecraft:air",
                    blocks_motion: id == "minecraft:stone",
                    blocks_motion_no_leaves: id == "minecraft:stone",
                    has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
                })
            })
            .unwrap()
            .is_some()
        {}
        let prepare_schedule = |batch: &super::structure_batch::StructureGenerationBatch,
                                neighborhood: &BiomeNeighborhood| {
            use super::schedule::{GenerationSchedule, GenerationStage};
            let mut schedule = GenerationSchedule::new();
            schedule.request(target, GenerationStage::Terrain).unwrap();
            loop {
                let (pos, stage) = schedule.next_ready().unwrap();
                if stage == GenerationStage::Terrain {
                    assert_eq!(pos, target);
                    break;
                }
                match stage {
                    GenerationStage::StructureStarts => assert!(batch.starts(pos).is_some()),
                    GenerationStage::StructureReferences => {
                        assert!(batch.references(pos).is_some())
                    }
                    GenerationStage::Biomes => {
                        assert!(neighborhood.chunk([pos.x, pos.z]).is_some())
                    }
                    _ => panic!("unexpected generation stage"),
                }
                schedule.complete(pos, stage).unwrap();
            }
            schedule
        };
        let mut schedule = prepare_schedule(&batch, &neighborhood);
        let mut assembled = None;
        schedule
            .run_terrain_with_structures(
                &mut batch,
                &mut data,
                &mut CarverCache::default(),
                &neighborhood,
                &tags,
                &mut assembled,
                target,
                "minecraft:overworld",
                &order,
                classify,
                |value| {
                    Ok(native_world::loaded::BlockState {
                        name: value.as_str().unwrap().into(),
                        properties: BTreeMap::new(),
                    })
                },
            )
            .unwrap();
        assert_eq!(
            schedule.completed(target),
            Some(super::schedule::GenerationStage::Terrain)
        );
        let snapshot = assembled.as_ref().unwrap().snapshot();
        for local_z in 0..16usize {
            for local_x in 0..16usize {
                for y in 0..16usize {
                    let block = snapshot
                        .block(x * 16 + local_x as i32, y as i32, z * 16 + local_z as i32)
                        .unwrap();
                    assert_eq!(
                        block.name,
                        actual.states[(local_z * 16 + local_x) * 16 + y]
                            .as_str()
                            .unwrap()
                    );
                }
            }
        }
        let mut failed_schedule = prepare_schedule(&batch, &neighborhood);
        let mut failed_world = None;
        assert!(
            failed_schedule
                .run_terrain_with_structures(
                    &mut batch,
                    &mut data,
                    &mut CarverCache::default(),
                    &neighborhood,
                    &tags,
                    &mut failed_world,
                    target,
                    "minecraft:overworld",
                    &order,
                    classify,
                    |_| anyhow::bail!("unknown block"),
                )
                .is_err()
        );
        assert!(failed_world.is_none());
        assert_eq!(
            failed_schedule.completed(target),
            Some(super::schedule::GenerationStage::Biomes)
        );
        assert!(batch.references(target).is_none());

        // Make the structure's initial Y=64 piece overlap generated terrain
        // and let a material rule depend on the beardifier contribution.
        let mut tall = definition();
        tall["settings"]["noise"]["height"] = json!(96);
        tall["settings"]["material_rule"] = json!({
            "type":"ore_vein", "density":{"type":"beardifier"}, "richness":1,
            "filler_gap":-1, "raw_ore_chance":1, "ore_block":"minecraft:dirt",
            "raw_ore_block":"minecraft:dirt", "filler_block":"minecraft:dirt"
        });
        let mut tall_generator =
            TerrainGenerator::with_structure_context(&mut data, &tall, 42, 0, 96).unwrap();
        let mut tall_neighborhood = tall_generator.biome_neighborhood().unwrap();
        for dz in -1..=1 {
            for dx in -1..=1 {
                tall_neighborhood
                    .insert(Arc::new(
                        tall_generator
                            .generate_biomes([x + dx, z + dz], &mut DensityEvaluator::default())
                            .unwrap(),
                    ))
                    .unwrap();
            }
        }
        let tall_rules = StructureBiomes::load(&mut data, [structure_id.clone()]).unwrap();
        let mut tall_batch = super::structure_batch::StructureGenerationBatch::new(
            tall_generator,
            tall_rules,
            vec![ResourceId::parse("example:sparse").unwrap()],
        )
        .unwrap();
        tall_batch.request_references(target).unwrap();
        while tall_batch
            .step(&mut data, &mut |v| {
                let id = v.as_str().unwrap();
                Ok(BlockHeightFlags {
                    is_air: id == "minecraft:air",
                    blocks_motion: id == "minecraft:stone",
                    blocks_motion_no_leaves: id == "minecraft:stone",
                    has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
                })
            })
            .unwrap()
            .is_some()
        {}
        let tall_order: Vec<_> = tall_batch
            .terrain_start_keys(target)
            .unwrap()
            .into_iter()
            .collect();
        let with_structure = tall_batch
            .generate_carved_surface(
                &mut data,
                target,
                &tall_neighborhood,
                &tags,
                &mut CarverCache::default(),
                &tall_order,
                classify,
            )
            .unwrap();
        let mut without =
            TerrainGenerator::without_terrain_adjustments(&mut data, &tall, 42, 0, 96).unwrap();
        let without_structure = without
            .generate_carved_surface(
                &mut data,
                &mut DensityEvaluator::default(),
                &mut CarverCache::default(),
                [x, z],
                &tall_neighborhood,
                &tags,
                classify,
            )
            .unwrap();
        assert!(
            with_structure
                .states
                .iter()
                .zip(&without_structure.states)
                .any(|(a, b)| a != b),
            "generated structure must change terrain material"
        );
        for dz in -1..=1 {
            for dx in -1..=1 {
                if dx != 0 || dz != 0 {
                    tall_batch
                        .request_references(ChunkPos {
                            x: x + dx,
                            z: z + dz,
                        })
                        .unwrap();
                }
            }
        }
        while tall_batch
            .step(&mut data, &mut |v| {
                let id = v.as_str().unwrap();
                Ok(BlockHeightFlags {
                    is_air: id == "minecraft:air",
                    blocks_motion: id == "minecraft:stone",
                    blocks_motion_no_leaves: id == "minecraft:stone",
                    has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
                })
            })
            .unwrap()
            .is_some()
        {}
        let mut tall_schedule = prepare_schedule(&tall_batch, &tall_neighborhood);
        let mut tall_world = None;
        tall_schedule
            .run_terrain_with_structures(
                &mut tall_batch,
                &mut data,
                &mut CarverCache::default(),
                &tall_neighborhood,
                &tags,
                &mut tall_world,
                target,
                "minecraft:overworld",
                &tall_order,
                classify,
                |value| {
                    Ok(native_world::loaded::BlockState {
                        name: value.as_str().unwrap().into(),
                        properties: BTreeMap::new(),
                    })
                },
            )
            .unwrap();
        let tall_snapshot = tall_world.unwrap().snapshot();
        let mut adjusted_blocks = 0;
        for local_z in 0..16usize {
            for local_x in 0..16usize {
                for y in 0..96usize {
                    let index = (local_z * 16 + local_x) * 96 + y;
                    let block = tall_snapshot
                        .block(x * 16 + local_x as i32, y as i32, z * 16 + local_z as i32)
                        .unwrap();
                    assert_eq!(block.name, with_structure.states[index].as_str().unwrap());
                    adjusted_blocks += usize::from(
                        with_structure.states[index] != without_structure.states[index],
                    );
                }
            }
        }
        assert!(adjusted_blocks > 0);

        // Transfer the actual structure generator and verified intermediate
        // stages into the same terrain batch used by the client.
        let fresh_tags =
            native_resources::carver::tags::CarverBlockTags::load(&mut data, &registry).unwrap();
        let mut fresh = FreshTerrainBatch::new_with_prepared_structures(
            tall_batch,
            BTreeMap::from([(target, tall_order)]),
            fresh_tags,
            "minecraft:overworld",
        )
        .unwrap();
        fresh.request(target).unwrap();
        while fresh
            .step(&mut data, &mut |value| classify(value), &mut |value| {
                Ok(native_world::loaded::BlockState {
                    name: value.as_str().unwrap().into(),
                    properties: BTreeMap::new(),
                })
            })
            .unwrap()
            .is_some()
        {}
        assert!(fresh.is_complete());
        let actual_world = fresh.snapshot().unwrap();
        for local_z in 0..16usize {
            for local_x in 0..16usize {
                for y in 0..96usize {
                    let wx = x * 16 + local_x as i32;
                    let wz = z * 16 + local_z as i32;
                    assert_eq!(
                        actual_world.block(wx, y as i32, wz),
                        tall_snapshot.block(wx, y as i32, wz)
                    );
                }
            }
        }
        assert!(fresh.request_features(target).is_err());
        assert!(fresh.into_parts().is_err());

        // A single reference stage does not cover the larger terrain plan.
        // Reject that request before recording any generation work.
        let generator =
            TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16).unwrap();
        let rules = StructureBiomes::load(&mut data, [structure_id.clone()]).unwrap();
        let mut partial = super::structure_batch::StructureGenerationBatch::new(
            generator,
            rules,
            vec![ResourceId::parse("example:sparse").unwrap()],
        )
        .unwrap();
        partial.request_references(target).unwrap();
        while partial
            .step(&mut data, &mut |v| {
                let id = v.as_str().unwrap();
                Ok(BlockHeightFlags {
                    is_air: id == "minecraft:air",
                    blocks_motion: id == "minecraft:stone",
                    blocks_motion_no_leaves: id == "minecraft:stone",
                    has_fluid: matches!(id, "minecraft:water" | "minecraft:lava"),
                })
            })
            .unwrap()
            .is_some()
        {}
        let partial_order = partial
            .terrain_start_keys(target)
            .unwrap()
            .into_iter()
            .collect();
        let partial_tags =
            native_resources::carver::tags::CarverBlockTags::load(&mut data, &registry).unwrap();
        let mut partial_fresh = FreshTerrainBatch::new_with_prepared_structures(
            partial,
            BTreeMap::from([(target, partial_order)]),
            partial_tags,
            "minecraft:overworld",
        )
        .unwrap();
        assert!(partial_fresh.request(target).is_err());
        assert_eq!(partial_fresh.schedule().requested_chunks(), 0);

        data.0.insert(
            "data/example/worldgen/structure/pyramid.json".into(),
            serde_json::to_vec(
                &json!({"type":"minecraft:stronghold","biomes":["minecraft:plains"]}),
            )
            .unwrap(),
        );
        let generator =
            TerrainGenerator::with_structure_context(&mut data, &definition(), 42, 0, 16).unwrap();
        let rules = StructureBiomes::load(&mut data, [structure_id]).unwrap();
        let mut failing = super::structure_batch::StructureGenerationBatch::new(
            generator,
            rules,
            vec![ResourceId::parse("example:sparse").unwrap()],
        )
        .unwrap();
        failing.request_references(target).unwrap();
        let error = loop {
            match failing.step(&mut data, &mut |_| {
                panic!("unsupported structure must fail before classification")
            }) {
                Ok(Some(_)) => {}
                Ok(None) => panic!("unsupported structure was silently skipped"),
                Err(error) => break error,
            }
        };
        assert!(format!("{error:#}").contains("unsupported simple structure"));
        assert!(format!("{error:#}").contains("structure set example:sparse at chunk"));
        assert!(!failing.is_complete());
        assert!(failing.starts(target).is_none());
        assert!(failing.capture_starts(target).is_err());
        assert!(failing.references(target).is_none());
        assert!(failing.request_references(target).is_err());
    }

    #[test]
    fn carving_uses_noise_height_not_larger_dimension_height() {
        let mut data = Data;
        let mut generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, -16, 48)
                .unwrap();
        let mut evaluator = DensityEvaluator::default();
        let mut cache = CarverCache::default();
        let mask = generator
            .generate_carving_mask(&mut data, &mut evaluator, &mut cache, [0, 0])
            .unwrap();
        assert!(mask.is_empty());
        assert_eq!((mask.min_y(), mask.max_y()), (1, 8));
    }
    #[test]
    fn ring_search_shortcuts_preserve_random_results_for_fixed_biomes() {
        use native_resources::structure_placement::{ConcentricRingsPlacement, find_ring_biome};
        let mut data = Data;
        let generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)
                .unwrap();
        for (biome, all) in [("minecraft:plains", true), ("minecraft:the_end", false)] {
            let placement=ConcentricRingsPlacement::decode(&json!({"type":"concentric_rings","distance":8,"spread":3,"count":5,"salt":0,"preferred_biomes":biome})).unwrap();
            let actual = generator
                .concentric_structure_positions(
                    &mut data,
                    &mut DensityEvaluator::default(),
                    &placement,
                )
                .unwrap();
            let expected = placement
                .positions_with_search(42, |initial, rng| {
                    find_ring_biome(initial, rng, |_| Ok(all))
                })
                .unwrap();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn parallel_stronghold_ring_search_matches_point_sampling() -> Result<()> {
        use native_resources::{
            packs::ResourceStack,
            structure_placement::{ConcentricRingsPlacement, find_ring_biome},
            surface_biomes::SurfaceBiomes,
        };
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = ResourceStack::open(&game)?;
        let preset: Value = serde_json::from_slice(
            &resources
                .read_builtin_data("data/minecraft/worldgen/world_preset/normal.json")?
                .context("normal preset missing")?,
        )?;
        let placement = ConcentricRingsPlacement::load(
            &mut resources,
            &ResourceId::parse("minecraft:strongholds")?,
        )?;
        for seed in [1, 42] {
            let generator = TerrainGenerator::with_structure_context(
                &mut resources,
                &preset["dimensions"]["minecraft:overworld"]["generator"],
                seed,
                -64,
                384,
            )?;
            let actual = generator.concentric_structure_positions(
                &mut resources,
                &mut DensityEvaluator::default(),
                &placement,
            )?;
            let selector = placement.preferred_biomes();
            let allowed = SurfaceBiomes::load(&mut resources, std::slice::from_ref(selector))?;
            let mut preferred = BTreeSet::new();
            for biome in &generator.possible_biomes {
                if allowed.matches(selector, biome)? {
                    preferred.insert(biome.clone());
                }
            }
            if seed == 1
                && std::thread::available_parallelism().is_ok_and(|workers| workers.get() > 1)
            {
                let parallel = generator
                    .parallel_ring_positions(&placement, &preferred)
                    .context("parallel ring workers did not complete")?;
                assert_eq!(actual, parallel);
            }
            let mut source = generator.source.fresh_sampler();
            let mut evaluator = DensityEvaluator::default();
            let expected = placement.positions_with_search(seed, |initial, random| {
                source.reset_search_history();
                find_ring_biome(initial, random, |quart| {
                    Ok(preferred.contains(source.sample_quart(
                        generator.noise.router(),
                        &mut evaluator,
                        quart,
                    )))
                })
            })?;
            assert_eq!(
                actual, expected,
                "stronghold ring positions differ for seed {seed}"
            );
        }
        Ok(())
    }

    #[test]
    fn fresh_terrain_connects_biome_carvers_aquifer_and_block_tag() {
        use native_resources::carver::tags::CarverBlockTags;
        use std::collections::BTreeSet;
        struct CarvingData;
        impl ResourceProvider for CarvingData {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok(if path == "data/minecraft/worldgen/biome/plains.json" {
                    Some(br#"{"has_precipitation":true,"temperature":0.8,"carvers":["minecraft:test"]}"#.to_vec())
                } else if path == "data/minecraft/worldgen/carver/test.json" {
                    Some(br#"{"type":"minecraft:cave","probability":1,"y":{"absolute":4},"count":1,"thickness":2,"room_vertical_radius_multiplier":1,"horizontal_radius_multiplier":1,"vertical_radius_multiplier":1,"floor_level":-1}"#.to_vec())
                } else if path == "data/minecraft/tags/block/uncarvable.json" {
                    Some(br#"{"values":["minecraft:bedrock"]}"#.to_vec())
                } else if path.starts_with("data/minecraft/worldgen/noise/") {
                    Some(br#"{"base_octave":-4,"octave_count":2}"#.to_vec())
                } else {
                    None
                })
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                ensure!(folder == "worldgen/biome", "unexpected registry");
                Ok(vec![ResourceId::parse("minecraft:plains")?])
            }
        }
        let mut data = CarvingData;
        let registry: BTreeSet<_> = ["air", "bedrock", "stone", "dirt", "water", "lava"]
            .into_iter()
            .map(|v| format!("minecraft:{v}"))
            .collect();
        let tags = CarverBlockTags::load(&mut data, &registry).unwrap();
        let mut generator =
            TerrainGenerator::without_terrain_adjustments(&mut data, &definition(), 42, 0, 16)
                .unwrap();
        let mut evaluator = DensityEvaluator::default();
        let mut neighborhood = generator.biome_neighborhood().unwrap();
        for x in -1..=1 {
            for z in -1..=1 {
                neighborhood
                    .insert(Arc::new(
                        generator.generate_biomes([x, z], &mut evaluator).unwrap(),
                    ))
                    .unwrap();
            }
        }
        let mut cache = CarverCache::default();
        let expected = generator
            .generate_carving_mask(&mut data, &mut evaluator, &mut cache, [0, 0])
            .unwrap();
        assert!(!expected.is_empty());
        let generated = generator
            .generate_carved_surface(
                &mut data,
                &mut evaluator,
                &mut cache,
                [0, 0],
                &neighborhood,
                &tags,
                |state| {
                    let id = state.as_str().unwrap_or("");
                    Ok(CarverBlockState {
                        is_air: id == "minecraft:air",
                        has_fluid: id == "minecraft:water" || id == "minecraft:lava",
                    })
                },
            )
            .unwrap();
        for x in 0..16u8 {
            for z in 0..16u8 {
                for y in 0..16i32 {
                    let index = (usize::from(z) * 16 + usize::from(x)) * 16 + y as usize;
                    let block = generated.states[index].as_str().unwrap();
                    let wanted = if expected.contains(x, y, z) {
                        if y < 8 {
                            "minecraft:water"
                        } else {
                            "minecraft:air"
                        }
                    } else {
                        "minecraft:dirt"
                    };
                    assert_eq!(block, wanted, "({x},{y},{z})");
                    assert!(!generated.fluid_updates[index]);
                }
            }
        }
    }
}
