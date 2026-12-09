//! Construct an isolated postprocessing pass from captured generation data.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use native_persistence::heightmap::{FullHeightmaps, HeightBounds, generated_full_heightmaps};
use native_resources::{
    block_registry::GeneratedBlockRegistry,
    packs::{ResourceId, ResourceProvider},
};
use native_world::{
    generation_light::{QueuedSectionLightTracker, VisibleLightSnapshot},
    loaded::{BlockState, ChunkPos},
};

use super::{
    CapturedGenerationLightView, CarvedTerrainWorld, GeneratedPostprocessing,
    PostprocessingSectionLightContext, QueuedGenerationLightEngine,
    chunk_ticks::{ConvertedChunkTicks, SavedTick},
    postprocessing::{
        ConvertedChunkPostprocessing, ConvertedPostprocessingRegion, PostprocessingTask,
    },
    postprocessing_world::{ConvertedBlockEntities, PostprocessingLightCheckpoint},
};

type CapturedLightDrain = (
    VisibleLightSnapshot,
    Option<Arc<QueuedSectionLightTracker>>,
    Option<BTreeMap<ChunkPos, Arc<[i32; 256]>>>,
);

#[cfg(test)]
use super::StagedGenerationLightEngine;

/// Non-writable components of a captured postprocessing result. Sections,
/// entity sidecars, source metadata and live state require separate validation.
#[derive(Clone)]
pub struct CapturedPostprocessedChunkData {
    pub heightmaps: native_persistence::nbt::Tag,
    pub block_ticks: native_persistence::nbt::Tag,
    pub fluid_ticks: native_persistence::nbt::Tag,
    pub block_entities: native_persistence::nbt::Tag,
}

/// A converted chunk's preview, including marks that still need processing.
/// Source documents, light, entity sidecars and live state remain separate.
pub struct CapturedConvertedChunkData {
    pub data: CapturedPostprocessedChunkData,
    pub deferred_postprocessing: Option<native_persistence::nbt::Tag>,
}

/// A worker-prepared view of every chunk registered by one captured pass.
/// Saving, publishing, and activating deferred chunks still require their
/// source and all other generated effects to be reconciled.
pub struct CapturedConvertedChunkPreview {
    source: Arc<()>,
    region: super::PostprocessedGeneratedRegion,
    chunks: BTreeMap<ChunkPos, CapturedConvertedChunkData>,
}

impl CapturedConvertedChunkPreview {
    /// The identity test does not replace validation of the source pass or
    /// of the live session that will eventually receive these chunks.
    pub fn matches_source(&self, source: &super::PostprocessedGeneratedRegion) -> bool {
        Arc::ptr_eq(&self.source, &source.identity)
    }

    pub fn region(&self) -> &super::PostprocessedGeneratedRegion {
        &self.region
    }

    pub fn chunks(&self) -> &BTreeMap<ChunkPos, CapturedConvertedChunkData> {
        &self.chunks
    }
}

pub(super) struct CapturedPostprocessingTags {
    pub(super) heightmaps: Arc<native_resources::heightmap_tags::HeightmapTags>,
    pub(super) mushroom: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    aquatic: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    leaf: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    snow: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    vegetation: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    fence: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    wall: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    bubble: Option<Arc<native_resources::fluid_tags::BubbleColumnTags>>,
    washed: Option<Arc<BTreeSet<String>>>,
    lava: Option<Arc<BTreeSet<String>>>,
    water: Option<Arc<BTreeSet<String>>>,
}

impl CapturedPostprocessingTags {
    pub(super) fn load(
        provider: &mut impl ResourceProvider,
        block_ids: &BTreeSet<String>,
    ) -> Result<Self> {
        let heightmaps = Arc::new(native_resources::heightmap_tags::HeightmapTags::load(
            provider, block_ids,
        )?);
        let load_tags = |provider: &mut _, names: &[&str]| -> Result<_> {
            let names = names
                .iter()
                .map(|name| ResourceId::parse(name))
                .collect::<Result<BTreeSet<_>>>()?;
            Ok(
                native_resources::ore_feature::OreBlockTags::load(provider, block_ids, &names)
                    .ok()
                    .map(Arc::new),
            )
        };
        Ok(Self {
            heightmaps,
            mushroom: load_tags(
                provider,
                &["minecraft:overrides_mushroom_light_requirement"],
            )?,
            leaf: load_tags(provider, &["minecraft:prevents_nearby_leaf_decay"])?,
            aquatic: load_tags(
                provider,
                &[
                    "minecraft:cannot_support_seagrass",
                    "minecraft:cannot_support_kelp",
                ],
            )?,
            snow: load_tags(provider, &["minecraft:snow"])?,
            vegetation: load_tags(provider, &["minecraft:supports_vegetation"])?,
            fence: load_tags(
                provider,
                &[
                    "minecraft:fences",
                    "minecraft:wooden_fences",
                    "minecraft:shulker_boxes",
                ],
            )?,
            wall: load_tags(
                provider,
                &[
                    "minecraft:walls",
                    "minecraft:wall_post_override",
                    "minecraft:shulker_boxes",
                ],
            )?,
            bubble: native_resources::fluid_tags::BubbleColumnTags::load(provider, block_ids)
                .ok()
                .map(Arc::new),
            washed: native_resources::fluid_tags::load_washed_away_blocks(provider, block_ids)
                .ok()
                .map(Arc::new),
            lava: native_resources::fluid_tags::load_lava(provider)
                .ok()
                .map(Arc::new),
            water: native_resources::fluid_tags::load_water(provider)
                .ok()
                .map(Arc::new),
        })
    }

    pub(super) fn apply(self, stage: &mut GeneratedPostprocessing) {
        stage.set_aquatic_tags(self.aquatic);
        stage.set_leaf_tags(self.leaf);
        stage.set_snow_tags(self.snow);
        stage.set_vegetation_tags(self.vegetation);
        stage.set_fence_tags(self.fence);
        stage.set_wall_tags(self.wall);
        stage.set_bubble_tags(self.bubble);
        stage.set_fluid_tags(self.washed, self.lava);
        stage.set_water_fluid_tags(self.water);
    }
}

impl CarvedTerrainWorld {
    /// Start an isolated postprocessing pass from the exact generated terrain,
    /// pending ticks, marks and converted heightmaps. The caller must bind the
    /// provider and registry to the same captured packs and separately verify
    /// live state, entity sidecars, light, rules and disk inputs before saving.
    pub fn begin_captured_postprocessing(
        &self,
        provider: &mut impl ResourceProvider,
        block_ids: &BTreeSet<String>,
        registry: &GeneratedBlockRegistry,
        region: ConvertedPostprocessingRegion,
        heightmaps: BTreeMap<ChunkPos, FullHeightmaps>,
        light: Option<VisibleLightSnapshot>,
    ) -> Result<GeneratedPostprocessing> {
        ensure!(!region.tasks.is_empty(), "no postprocessing chunks");
        ensure!(
            region.tasks.keys().eq(heightmaps.keys()),
            "heightmap chunk set differs"
        );
        ensure!(
            region.ticks.registration_order().len() == region.tasks.len()
                && region
                    .ticks
                    .registration_order()
                    .iter()
                    .all(|pos| region.tasks.contains_key(pos)),
            "postprocessing tick chunk set differs"
        );
        ensure!(
            light
                .as_ref()
                .is_none_or(VisibleLightSnapshot::has_block_channel),
            "block light is unavailable"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("dimension height overflow")?;
        let mut block_entities = BTreeMap::new();
        for (&pos, task) in &region.tasks {
            let ticks = region
                .ticks
                .chunk(pos)
                .context("postprocessing tick chunk is missing")?;
            block_entities.insert(
                pos,
                self.validate_captured_postprocessing_chunk(
                    pos,
                    task,
                    ticks,
                    &heightmaps[&pos],
                    registry,
                )?,
            );
        }
        let tags = CapturedPostprocessingTags::load(provider, block_ids)?;
        let mut stage = GeneratedPostprocessing::new(
            self.snapshot(),
            self.min_y,
            max_y,
            region,
            light,
            tags.mushroom.clone(),
            heightmaps,
            Some(Arc::clone(&tags.heightmaps)),
        );
        stage.set_block_entities(block_entities)?;
        // Captured proto-entities and entity sidecars have not been reconciled.
        // Leave entity candidates unknown, so callbacks that need them fail.
        tags.apply(&mut stage);
        Ok(stage)
    }

    /// Bind recorded proto-entities before callbacks start. `None` means the
    /// caller could not establish the candidate records. `Some` is not proof
    /// that saved sidecars or live entities are complete or unchanged.
    pub fn bind_captured_postprocessing_entity_candidates(
        &self,
        stage: &mut GeneratedPostprocessing,
        candidates: BTreeMap<ChunkPos, Option<Arc<Vec<native_persistence::nbt::Tag>>>>,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.world, &stage.source),
            "postprocessing terrain revision differs"
        );
        stage.set_entity_candidates(candidates)
    }

    /// Resume completed captured callbacks with the same terrain, frozen tags
    /// and light revision. The caller must keep live state unchanged.
    pub fn resume_captured_postprocessing(
        &self,
        registry: &GeneratedBlockRegistry,
        engine: &impl CapturedGenerationLightView,
        completed: &super::PostprocessedGeneratedRegion,
    ) -> Result<GeneratedPostprocessing> {
        self.validate_captured_postprocessing(completed)?;
        let mut covered: BTreeSet<_> = completed
            .chunks
            .iter()
            .copied()
            .chain(completed.deferred_chunks())
            .collect();
        covered.extend(completed.light_reads.iter().copied());
        let light = self.captured_postprocessing_light_input(
            engine,
            registry,
            completed.light_checkpoint.as_ref(),
            covered,
        )?;
        let heightmap_tags = completed
            .heightmap_tags
            .as_ref()
            .context("postprocessing heightmap tags are missing")?;
        GeneratedPostprocessing::from_completed(
            completed,
            Some(light),
            completed.mushroom_tags.clone(),
            Arc::clone(heightmap_tags),
        )
    }

    /// Recheck a captured pass without authorizing publication or saving.
    pub fn validate_captured_postprocessing(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.world, &completed.source),
            "postprocessing terrain revision differs"
        );
        ensure!(
            Arc::ptr_eq(&completed.world, &completed.sealed_world)
                && completed.edits == completed.sealed_edits
                && completed.read_chunks == completed.sealed_read_chunks
                && completed.light_reads == completed.sealed_light_reads
                && completed.light_checks == completed.sealed_checks
                && completed.chunks == completed.sealed_chunks,
            "postprocessing result was modified"
        );
        ensure!(!completed.chunks.is_empty(), "no postprocessed chunks");
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("dimension height overflow")?;
        ensure!(
            (self.min_y, max_y) == (completed.min_y, completed.max_y),
            "postprocessing bounds differ"
        );
        Ok(())
    }

    /// Preview all converted chunks, preserving the marks and pending ticks of
    /// neighbors that have not run their postprocessing callbacks. Run on a
    /// worker: preparing block entities and encoding queues can be expensive.
    /// A failed check or conversion leaves the completed pass unchanged.
    pub fn captured_converted_chunk_preview(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        engine: &impl CapturedGenerationLightView,
        registry: &GeneratedBlockRegistry,
        block_ids: &BTreeSet<String>,
        positions: impl IntoIterator<Item = ChunkPos>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<CapturedConvertedChunkPreview> {
        check()?;
        self.validate_captured_postprocessing(completed)?;
        let mut selected = BTreeSet::new();
        for pos in positions {
            check()?;
            ensure!(selected.insert(pos), "duplicate converted chunk");
        }
        let available: BTreeSet<_> = completed
            .chunks
            .iter()
            .copied()
            .chain(completed.deferred_chunks())
            .collect();
        let registered: BTreeSet<_> = completed
            .ticks()
            .registration_order()
            .iter()
            .copied()
            .collect();
        ensure!(
            !selected.is_empty() && selected == available,
            "all converted chunks must be selected"
        );
        ensure!(
            registered == available
                && registered.len() == completed.ticks().registration_order().len(),
            "converted tick registrations differ"
        );
        let mut marks = BTreeMap::new();
        for pos in completed.deferred_chunks() {
            check()?;
            marks.insert(pos, completed.deferred_postprocessing_data(pos)?);
        }
        let mut stage = self.resume_captured_postprocessing(registry, engine, completed)?;
        let mut deferred_entities = BTreeMap::new();
        for &pos in marks.keys() {
            check()?;
            deferred_entities.insert(pos, stage.capture_deferred_block_entities(pos)?);
        }
        check()?;
        let region = stage.finish()?;
        let data = self.captured_converted_chunk_data_inner(
            &region,
            registry,
            block_ids,
            selected,
            Some(&deferred_entities),
            &mut check,
        )?;
        let mut chunks = BTreeMap::new();
        for (pos, data) in data {
            check()?;
            chunks.insert(
                pos,
                CapturedConvertedChunkData {
                    data,
                    deferred_postprocessing: marks.remove(&pos),
                },
            );
        }
        ensure!(marks.is_empty(), "deferred chunk preview is missing");
        check()?;
        Ok(CapturedConvertedChunkPreview {
            source: Arc::clone(&completed.identity),
            region,
            chunks,
        })
    }

    /// Recheck both sealed passes and their identity before consuming a
    /// preview. Callers must separately validate all live and disk inputs.
    pub fn validate_captured_converted_preview(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        preview: &CapturedConvertedChunkPreview,
    ) -> Result<()> {
        self.validate_captured_postprocessing(completed)?;
        ensure!(
            preview.matches_source(completed),
            "converted preview is stale"
        );
        self.validate_captured_postprocessing(&preview.region)?;
        ensure!(
            preview.chunks.keys().copied().collect::<BTreeSet<_>>()
                == preview
                    .region
                    .ticks()
                    .registration_order()
                    .iter()
                    .copied()
                    .collect(),
            "converted preview coverage differs"
        );
        Ok(())
    }

    /// Encode heightmaps, pending LevelChunk ticks and promoted block entities
    /// from one sealed pass. This alone does not authorize a chunk save.
    pub fn captured_postprocessed_chunk_data(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        registry: &GeneratedBlockRegistry,
        block_ids: &BTreeSet<String>,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<BTreeMap<ChunkPos, CapturedPostprocessedChunkData>> {
        self.captured_converted_chunk_data_inner(
            completed,
            registry,
            block_ids,
            positions,
            None,
            &mut || Ok(()),
        )
    }

    fn captured_converted_chunk_data_inner(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        registry: &GeneratedBlockRegistry,
        block_ids: &BTreeSet<String>,
        positions: impl IntoIterator<Item = ChunkPos>,
        deferred_entities: Option<&BTreeMap<ChunkPos, native_persistence::nbt::Tag>>,
        check: &mut impl FnMut() -> Result<()>,
    ) -> Result<BTreeMap<ChunkPos, CapturedPostprocessedChunkData>> {
        use native_world::loaded::{SavedBlockTick, SavedFluidTick};
        check()?;
        self.validate_captured_postprocessing(completed)?;
        let mut selected = BTreeSet::new();
        for pos in positions {
            check()?;
            ensure!(selected.insert(pos), "duplicate postprocessed chunk");
            ensure!(
                completed.chunks.contains(&pos)
                    || (completed.deferred_tasks.contains_key(&pos)
                        && deferred_entities.is_some_and(|entities| entities.contains_key(&pos))),
                "chunk was not postprocessed"
            );
        }
        ensure!(!selected.is_empty(), "no postprocessed chunks selected");
        for edit in &completed.sealed_edits {
            check()?;
            if !selected.contains(&edit.chunk()) {
                continue;
            }
            let old = completed
                .source
                .block(edit.x, edit.y, edit.z)
                .context("original edited block is missing")?;
            let new = completed
                .world
                .block(edit.x, edit.y, edit.z)
                .context("postprocessed edited block is missing")?;
            if old != new {
                let has_entity = |state: &native_world::loaded::BlockState| {
                    registry
                        .is_canonical_state(&state.name, &state.properties)
                        .then(|| registry.has_block_entity(&state.name))
                        .flatten()
                        .context("edited block entity classification is unavailable")
                };
                ensure!(
                    (!has_entity(old)? && !has_entity(new)?)
                        || completed.permits_block_entity_edit(*edit, old, new),
                    "postprocessing changed an unvalidated block entity"
                );
            }
        }
        let time = completed.ticks().game_time();
        selected
            .into_iter()
            .map(|pos| {
                check()?;
                let ticks = completed
                    .ticks()
                    .chunk(pos)
                    .context("postprocessed tick container is missing")?;
                let blocks: Vec<_> = ticks
                    .blocks
                    .pack(time)
                    .into_iter()
                    .map(|tick| SavedBlockTick {
                        block: tick.kind,
                        position: tick.position,
                        delay: tick.delay,
                        priority: tick.priority,
                    })
                    .collect();
                let fluids: Vec<_> = ticks
                    .fluids
                    .pack(time)
                    .into_iter()
                    .map(|tick| SavedFluidTick {
                        fluid: tick.kind,
                        position: tick.position,
                        delay: tick.delay,
                        priority: tick.priority,
                    })
                    .collect();
                Ok((
                    pos,
                    CapturedPostprocessedChunkData {
                        heightmaps: completed
                            .heightmaps()
                            .get(&pos)
                            .context("postprocessed heightmaps are missing")?
                            .to_tag()?,
                        block_ticks: native_persistence::generated_ticks::encode_level_block_ticks(
                            pos,
                            &blocks,
                            |id| block_ids.contains(id),
                        )?,
                        fluid_ticks: native_persistence::generated_ticks::encode_level_fluid_ticks(
                            pos, &fluids,
                        )?,
                        block_entities: if completed.chunks.contains(&pos) {
                            completed.block_entity_data(pos)?
                        } else {
                            deferred_entities
                                .and_then(|entities| entities.get(&pos))
                                .context("deferred block entity snapshot is missing")?
                                .clone()
                        },
                    },
                ))
            })
            .collect()
    }

    /// Reconstruct missing POI sidecars from a sealed captured result. The
    /// caller must independently establish that storage and live tickets are
    /// absent and revalidate them before publishing these intermediate drafts.
    pub fn captured_postprocessed_missing_poi_snapshot(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        registry: &GeneratedBlockRegistry,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<BTreeMap<ChunkPos, Option<native_persistence::nbt::NamedTag>>> {
        self.captured_converted_missing_poi_inner(completed, registry, positions, false)
    }

    /// Prepare POI previews for completed and deferred converted chunks.
    /// Actual source sidecars and live tickets must still be checked.
    pub fn captured_converted_missing_poi_snapshot(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        preview: &CapturedConvertedChunkPreview,
        registry: &GeneratedBlockRegistry,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<BTreeMap<ChunkPos, Option<native_persistence::nbt::NamedTag>>> {
        self.validate_captured_converted_preview(completed, preview)?;
        self.captured_converted_missing_poi_inner(&preview.region, registry, positions, true)
    }

    fn captured_converted_missing_poi_inner(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        registry: &GeneratedBlockRegistry,
        positions: impl IntoIterator<Item = ChunkPos>,
        include_deferred: bool,
    ) -> Result<BTreeMap<ChunkPos, Option<native_persistence::nbt::NamedTag>>> {
        self.validate_captured_postprocessing(completed)?;
        let mut output = BTreeMap::new();
        for pos in positions {
            ensure!(
                completed.chunks.contains(&pos)
                    || (include_deferred && completed.deferred_tasks.contains_key(&pos)),
                "chunk was not postprocessed"
            );
            ensure!(!output.contains_key(&pos), "duplicate postprocessed chunk");
            ensure!(
                self.recorded_generation_poi_changes(pos)?.is_empty(),
                "generation POI changes require ordered reconciliation"
            );
            completed.ensure_poi_unchanged(pos, registry)?;
            let draft = native_persistence::poi::refresh_missing_chunk(
                native_persistence::world::ChunkPos { x: pos.x, z: pos.z },
                &completed.world,
                self.min_y,
                self.height,
                |state| {
                    ensure!(
                        registry.is_canonical_state(&state.name, &state.properties),
                        "unknown POI block state"
                    );
                    Ok(())
                },
            )?;
            output.insert(pos, draft);
        }
        ensure!(!output.is_empty(), "no postprocessed chunks selected");
        Ok(output)
    }

    /// Preview existing POI sidecars after a sealed captured pass. The caller
    /// must bind each source to the original terrain and recheck live tickets;
    /// this result does not authorize a world save.
    pub fn captured_postprocessed_existing_poi_snapshot<'a>(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        registry: &GeneratedBlockRegistry,
        sources: impl IntoIterator<Item = (ChunkPos, &'a native_persistence::world::SavedPoiChunk)>,
        validate_type: impl FnMut(&native_persistence::nbt::JavaString) -> Result<()>,
    ) -> Result<BTreeMap<ChunkPos, native_persistence::nbt::NamedTag>> {
        self.captured_converted_existing_poi_inner(
            completed,
            registry,
            sources,
            validate_type,
            false,
        )
    }

    /// Refresh captured existing POI sidecars against a converted preview.
    /// The caller must recheck the original sidecars and live tickets.
    pub fn captured_converted_existing_poi_snapshot<'a>(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        preview: &CapturedConvertedChunkPreview,
        registry: &GeneratedBlockRegistry,
        sources: impl IntoIterator<Item = (ChunkPos, &'a native_persistence::world::SavedPoiChunk)>,
        validate_type: impl FnMut(&native_persistence::nbt::JavaString) -> Result<()>,
    ) -> Result<BTreeMap<ChunkPos, native_persistence::nbt::NamedTag>> {
        self.validate_captured_converted_preview(completed, preview)?;
        self.captured_converted_existing_poi_inner(
            &preview.region,
            registry,
            sources,
            validate_type,
            true,
        )
    }

    fn captured_converted_existing_poi_inner<'a>(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        registry: &GeneratedBlockRegistry,
        sources: impl IntoIterator<Item = (ChunkPos, &'a native_persistence::world::SavedPoiChunk)>,
        mut validate_type: impl FnMut(&native_persistence::nbt::JavaString) -> Result<()>,
        include_deferred: bool,
    ) -> Result<BTreeMap<ChunkPos, native_persistence::nbt::NamedTag>> {
        self.validate_captured_postprocessing(completed)?;
        let mut output = BTreeMap::new();
        for (pos, source) in sources {
            ensure!(
                completed.chunks.contains(&pos)
                    || (include_deferred && completed.deferred_tasks.contains_key(&pos)),
                "chunk was not postprocessed"
            );
            ensure!(!output.contains_key(&pos), "duplicate postprocessed chunk");
            ensure!(
                self.recorded_generation_poi_changes(pos)?.is_empty(),
                "generation POI changes require ordered reconciliation"
            );
            completed.ensure_poi_unchanged(pos, registry)?;
            let position = native_persistence::world::ChunkPos { x: pos.x, z: pos.z };
            let draft = native_persistence::poi::refresh_existing_chunk(
                source,
                position,
                &completed.world,
                self.min_y,
                self.height,
                |state| {
                    ensure!(
                        registry.is_canonical_state(&state.name, &state.properties),
                        "unknown POI block state"
                    );
                    Ok(())
                },
                &mut validate_type,
            )?;
            ensure!(
                draft.discarded_positions.is_empty(),
                "existing POI refresh would discard records"
            );
            output.insert(pos, draft.document.context("existing POI data is missing")?);
        }
        ensure!(!output.is_empty(), "no postprocessed chunks selected");
        Ok(output)
    }

    /// Preview the light after pending postprocessing checks at a caller-chosen
    /// drain boundary. The result and the staged engine remain unchanged.
    pub fn captured_postprocessed_light_snapshot(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        engine: &impl CapturedGenerationLightView,
        registry: &GeneratedBlockRegistry,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<VisibleLightSnapshot> {
        self.captured_converted_light_snapshot_inner(completed, engine, registry, positions, false)
    }

    /// Continue the same observed engine through a completed postprocessing
    /// pass, retaining its queued and retained saved-light data. The caller
    /// must supply the actual drain boundaries and revalidate the original
    /// live observation before using the result. This does not install chunks,
    /// publish light arrays, or establish entity and save safety.
    pub fn captured_postprocessed_observed_light_engine(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        engine: &QueuedGenerationLightEngine,
        registry: &GeneratedBlockRegistry,
    ) -> Result<QueuedGenerationLightEngine> {
        self.captured_postprocessed_observed_light_engine_using(completed, engine, |state| {
            super::generated_state_is_air(registry, state)
        })
    }

    pub(super) fn captured_postprocessed_observed_light_engine_using(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        engine: &QueuedGenerationLightEngine,
        is_air: impl FnMut(&BlockState) -> Option<bool>,
    ) -> Result<QueuedGenerationLightEngine> {
        // Check the sealed ordered block transitions as well as their source
        // before rebinding the engine to the processed terrain.
        self.validate_captured_postprocessing(completed)?;
        completed.ordered_block_changes()?;
        let (_, queued, updated_sources) = self.captured_converted_light_drain_inner(
            completed,
            completed.chunks.iter().copied(),
            false,
            engine.tracker().active_chunks(),
            engine.sky_sources(),
            engine.postprocessing_section_context(),
            |positions| engine.snapshot(self, positions),
            true,
        )?;
        let tracker =
            Arc::unwrap_or_clone(queued.context("queued postprocessing light is missing")?);
        let previous_sources = completed
            .light_checkpoint
            .as_ref()
            .map_or(engine.sky_sources(), |saved| &saved.sky_sources);
        let sources = updated_sources.unwrap_or_else(|| previous_sources.clone());
        let mut result = QueuedGenerationLightEngine::new_from_world(
            Arc::clone(&completed.world),
            self.seed,
            crate::loaded::BuildBounds {
                min_y: completed.min_y,
                max_y: completed.max_y,
            },
            tracker,
            engine.registered_positions(),
            sources,
            engine.tracker().snapshot().has_sky_channel(),
            is_air,
        )?;
        result.feature_context = engine.feature_context.clone();
        Ok(result)
    }

    /// Drain light for a preview that also contains deferred converted chunks.
    /// The original captured pass is checked again; this is not a live light
    /// engine update or permission to publish the preview.
    pub fn captured_converted_light_snapshot(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        preview: &CapturedConvertedChunkPreview,
        engine: &impl CapturedGenerationLightView,
        registry: &GeneratedBlockRegistry,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<VisibleLightSnapshot> {
        self.validate_captured_converted_preview(completed, preview)?;
        self.captured_converted_light_snapshot_inner(
            &preview.region,
            engine,
            registry,
            positions,
            true,
        )
    }

    fn captured_converted_light_snapshot_inner(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        engine: &impl CapturedGenerationLightView,
        registry: &GeneratedBlockRegistry,
        positions: impl IntoIterator<Item = ChunkPos>,
        include_deferred: bool,
    ) -> Result<VisibleLightSnapshot> {
        let (visible, _, _) = self.captured_converted_light_drain_inner(
            completed,
            positions,
            include_deferred,
            engine.active_chunks(),
            engine.sky_source_columns(),
            engine.postprocessing_section_context(),
            |positions| engine.visible_snapshot(self, positions, registry),
            false,
        )?;
        Ok(visible)
    }

    #[allow(clippy::too_many_arguments)]
    fn captured_converted_light_drain_inner(
        &self,
        completed: &super::PostprocessedGeneratedRegion,
        positions: impl IntoIterator<Item = ChunkPos>,
        include_deferred: bool,
        active: &BTreeSet<ChunkPos>,
        initial_sources: &BTreeMap<ChunkPos, Arc<[i32; 256]>>,
        context: Option<PostprocessingSectionLightContext<'_>>,
        snapshot: impl FnMut(BTreeSet<ChunkPos>) -> Result<VisibleLightSnapshot>,
        capture_queue: bool,
    ) -> Result<CapturedLightDrain> {
        self.validate_captured_postprocessing(completed)?;
        let mut covered = BTreeSet::new();
        for pos in positions {
            ensure!(covered.insert(pos), "duplicate postprocessed light chunk");
            ensure!(
                completed.chunks.contains(&pos)
                    || (include_deferred && completed.deferred_tasks.contains_key(&pos)),
                "light chunk was not postprocessed"
            );
        }
        ensure!(!covered.is_empty(), "no postprocessed light chunks");
        covered.extend(completed.light_reads.iter().copied());
        let bounds = native_world::block_light::LightBounds::new(completed.min_y, completed.max_y)
            .context("unsupported postprocessing light bounds")?;
        let checkpoint = completed.light_checkpoint.as_ref();
        let drained = checkpoint.map_or(0, |saved| saved.drained_checks);
        let pending = completed
            .sealed_checks
            .get(drained..)
            .context("invalid postprocessing light checkpoint")?;
        let drained_statuses = checkpoint.map_or(0, |saved| saved.drained_statuses);
        let pending_statuses = completed
            .light_section_statuses
            .get(drained_statuses..)
            .context("invalid section light checkpoint")?;
        super::terrain_batch::extend_postprocessing_light_coverage(&mut covered, pending)?;
        super::terrain_batch::extend_postprocessing_section_coverage(
            &mut covered,
            pending_statuses,
        )?;
        let before =
            self.captured_postprocessing_light_input_with(checkpoint, covered, snapshot)?;
        completed.validate_observed_light(&before)?;
        let previous_world =
            checkpoint.map_or(completed.source.as_ref(), |saved| saved.world.as_ref());
        let previous_sources = checkpoint.map_or(initial_sources, |saved| &saved.sky_sources);
        let updated_sources = if before.has_sky_channel() {
            super::terrain_batch::updated_postprocessing_sky_sources(
                previous_world,
                &completed.world,
                pending,
                bounds,
                previous_sources,
            )?
        } else {
            None
        };
        let checks: Vec<_> = pending.iter().map(|pos| [pos.x, pos.y, pos.z]).collect();
        let (visible, _, queued) =
            super::postprocessing_world::drain_postprocessing_light_with_sections(
                &completed.world,
                bounds,
                &before,
                active,
                updated_sources.as_ref().unwrap_or(previous_sources),
                initial_sources,
                &checks,
                &completed.light_section_statuses,
                checkpoint,
                context,
                capture_queue,
            )?;
        Ok((visible, queued, updated_sources))
    }

    /// Add a validated, deferred neighbor after an isolated attempt reported
    /// it missing. The caller must confirm the exact requested position and
    /// supply a light snapshot covering every previously registered column.
    pub fn register_captured_postprocessing_neighbor(
        &self,
        stage: &mut GeneratedPostprocessing,
        engine: &impl CapturedGenerationLightView,
        registry: &GeneratedBlockRegistry,
        position: ChunkPos,
        converted: ConvertedChunkPostprocessing,
        heightmaps: FullHeightmaps,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.world, &stage.source),
            "postprocessing terrain revision differs"
        );
        let light = if stage.light.is_some() {
            let mut covered = stage.light_input_positions();
            covered.insert(position);
            Some(self.captured_postprocessing_light_input(
                engine,
                registry,
                stage.light_checkpoint.as_ref(),
                covered,
            )?)
        } else {
            None
        };
        match (&stage.light, &light) {
            (None, None) => {}
            (Some(_), Some(after)) => stage.validate_light_input(after)?,
            _ => anyhow::bail!("postprocessing light coverage differs"),
        }
        let entities = self.validate_captured_postprocessing_chunk(
            position,
            &converted.task,
            &converted.ticks,
            &heightmaps,
            registry,
        )?;
        stage.register_retry_neighbor(position, converted, entities, heightmaps, light)
    }

    /// Register a retry neighbor and its already captured proto-entity records.
    /// The caller must still establish sidecar and live-entity completeness.
    #[allow(clippy::too_many_arguments)]
    pub fn register_captured_postprocessing_neighbor_with_entities(
        &self,
        stage: &mut GeneratedPostprocessing,
        engine: &impl CapturedGenerationLightView,
        registry: &GeneratedBlockRegistry,
        position: ChunkPos,
        converted: ConvertedChunkPostprocessing,
        heightmaps: FullHeightmaps,
        candidates: Option<Arc<Vec<native_persistence::nbt::Tag>>>,
    ) -> Result<()> {
        self.register_captured_postprocessing_neighbor(
            stage, engine, registry, position, converted, heightmaps,
        )?;
        if let Some(candidates) = candidates {
            stage.set_registered_entity_candidates(position, candidates);
        }
        Ok(())
    }

    /// Drain checks recorded by captured postprocessing at an explicit caller
    /// selected boundary. A failure leaves the stage and light checkpoint intact.
    pub fn drain_captured_postprocessing_light(
        &self,
        stage: &mut GeneratedPostprocessing,
        engine: &impl CapturedGenerationLightView,
        registry: &GeneratedBlockRegistry,
    ) -> Result<bool> {
        ensure!(!stage.failed, "generated postprocessing attempt failed");
        ensure!(
            Arc::ptr_eq(&self.world, &stage.source),
            "postprocessing terrain revision differs"
        );
        let checkpoint = stage.light_checkpoint.as_ref();
        let drained = checkpoint.map_or(0, |saved| saved.drained_checks);
        let pending = stage
            .light_checks
            .get(drained..)
            .context("invalid postprocessing light checkpoint")?;
        let drained_statuses = checkpoint.map_or(0, |saved| saved.drained_statuses);
        let pending_statuses = stage
            .light_section_statuses
            .get(drained_statuses..)
            .context("invalid section light checkpoint")?;
        if pending.is_empty() && pending_statuses.is_empty() {
            return Ok(false);
        }
        let mut covered = stage.light_input_positions();
        super::terrain_batch::extend_postprocessing_light_coverage(&mut covered, pending)?;
        super::terrain_batch::extend_postprocessing_section_coverage(
            &mut covered,
            pending_statuses,
        )?;
        let before =
            self.captured_postprocessing_light_input(engine, registry, checkpoint, covered)?;
        stage.validate_light_input(&before)?;
        stage.drain_recorded_light_with_sections(
            before,
            engine.active_chunks(),
            engine.sky_source_columns(),
            engine.postprocessing_section_context(),
        )
    }

    fn captured_postprocessing_light_input(
        &self,
        engine: &impl CapturedGenerationLightView,
        registry: &GeneratedBlockRegistry,
        checkpoint: Option<&PostprocessingLightCheckpoint>,
        covered: BTreeSet<ChunkPos>,
    ) -> Result<VisibleLightSnapshot> {
        self.captured_postprocessing_light_input_with(checkpoint, covered, |positions| {
            engine.visible_snapshot(self, positions, registry)
        })
    }

    fn captured_postprocessing_light_input_with(
        &self,
        checkpoint: Option<&PostprocessingLightCheckpoint>,
        covered: BTreeSet<ChunkPos>,
        mut snapshot: impl FnMut(BTreeSet<ChunkPos>) -> Result<VisibleLightSnapshot>,
    ) -> Result<VisibleLightSnapshot> {
        let Some(checkpoint) = checkpoint else {
            return snapshot(covered);
        };
        // Validate the engine against this terrain even when every requested
        // column is already present in the checkpoint.
        snapshot(BTreeSet::new())?;
        let mut before = checkpoint.visible.clone();
        let missing: BTreeSet<_> = covered
            .into_iter()
            .filter(|pos| before.complete_column(*pos).is_none())
            .collect();
        if !missing.is_empty() {
            let fresh = match &checkpoint.queued {
                Some(queued) => queued.snapshot().clone(),
                None => snapshot(missing.clone())?,
            };
            for pos in missing {
                let column = fresh
                    .complete_column(pos)
                    .context("new postprocessing light column is missing")?;
                ensure!(
                    before.insert_complete_column(pos, column).is_none(),
                    "postprocessing light column changed"
                );
            }
        }
        Ok(before)
    }

    fn validate_captured_postprocessing_chunk(
        &self,
        pos: ChunkPos,
        task: &PostprocessingTask,
        ticks: &ConvertedChunkTicks,
        heightmaps: &FullHeightmaps,
        registry: &GeneratedBlockRegistry,
    ) -> Result<ConvertedBlockEntities> {
        ensure!(
            self.world.chunks.contains_key(&pos),
            "postprocessing terrain chunk is missing"
        );
        let marks = self
            .postprocessing_marks_to_date(pos)
            .context("postprocessing marks are missing")?;
        ensure!(
            task.unstarted_marks()? == &marks,
            "postprocessing marks differ from terrain"
        );
        ensure!(
            ticks.blocks.peek().is_none() && ticks.fluids.peek().is_none(),
            "postprocessing ticks are already active"
        );
        let blocks: Vec<_> = self
            .world
            .saved_block_ticks
            .get(&pos)
            .into_iter()
            .flatten()
            .map(|tick| SavedTick {
                kind: tick.block.clone(),
                position: tick.position,
                delay: tick.delay,
                priority: tick.priority,
            })
            .collect();
        let fluids: Vec<_> = self
            .world
            .saved_fluid_ticks
            .get(&pos)
            .into_iter()
            .flatten()
            .map(|tick| SavedTick {
                kind: tick.fluid.clone(),
                position: tick.position,
                delay: tick.delay,
                priority: tick.priority,
            })
            .collect();
        ensure!(
            ticks.blocks.pack(0) == blocks && ticks.fluids.pack(0) == fluids,
            "postprocessing ticks differ from terrain"
        );
        let bounds = HeightBounds {
            min_y: self.min_y,
            max_y: self
                .min_y
                .checked_add(self.height)
                .context("dimension height overflow")?,
        };
        let expected = generated_full_heightmaps(bounds, &self.generated_heightmap_data(pos)?)?;
        ensure!(
            heightmaps.to_tag()? == expected,
            "postprocessing heightmaps differ from terrain"
        );
        ConvertedBlockEntities::from_proto(
            self.generated_block_entity_data(pos, registry)?,
            self.generated_entity_order.get(&pos).map(Arc::as_ref),
            self.generated_pending_order.get(&pos).map(Arc::as_ref),
        )
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::super::{FreshGenerationLightTracker, MaterializedTerrain};
    use super::*;
    use native_world::loaded::{BLOCK_COUNT, BlockPosition, BlockState, Chunk, Section, World};

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn captured_completed_pass_resumes_deferred_without_replaying_ticks() -> Result<()> {
        use super::super::PostprocessingAttempt;
        use super::super::chunk_ticks::{ChunkTicks, RegionTicks, SavedTick};
        use super::super::entity_order::PendingPositions;
        use native_core::postprocessing::PostProcessing;
        use native_persistence::nbt::{Tag, TagType};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let ids = resources.vanilla_block_ids()?;
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let mut world = World::new("minecraft:overworld");
        let stone = world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let sand = world.intern_state(BlockState {
            name: "minecraft:sand".into(),
            properties: BTreeMap::new(),
        });
        let barrel = world.intern_state(BlockState {
            name: "minecraft:barrel".into(),
            properties: registry
                .default_properties("minecraft:barrel")
                .context("barrel state is unavailable")?,
        });
        let chest = world.intern_state(BlockState {
            name: "minecraft:chest".into(),
            properties: registry
                .default_properties("minecraft:chest")
                .context("chest state is unavailable")?,
        });
        for pos in [first, second] {
            let mut blocks = Box::new([stone; BLOCK_COUNT]);
            if pos == first {
                blocks[8 + 8 * 16 + 8 * 256] = sand;
                blocks[1 + 1 * 16 + 2 * 256] = barrel;
            } else {
                blocks[1 + 1 * 16 + 2 * 256] = chest;
            }
            world.chunks.insert(
                pos,
                Arc::new(Chunk {
                    position: pos,
                    status: Some("minecraft:spawn".into()),
                    block_light_correct: false,
                    sections: BTreeMap::from([(
                        0,
                        Arc::new(Section {
                            blocks: Some(blocks),
                            biomes: None,
                            block_light: None,
                            sky_light: None,
                        }),
                    )]),
                }),
            );
        }
        let terrain = CarvedTerrainWorld::new(MaterializedTerrain {
            world,
            position: first,
            seed: 42,
            min_y: 0,
            height: 16,
            postprocessing: Arc::from(vec![false; BLOCK_COUNT]),
            noise_postprocessing: None,
            surface_postprocessing: None,
            carver_postprocessing: None,
        });
        let engine =
            StagedGenerationLightEngine::new(FreshGenerationLightTracker::new(&terrain, false)?);
        let mut marks = PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
        marks.mark(8, 8, 8);
        let mut deferred_marks =
            PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
        deferred_marks.mark(18, 8, 8);
        deferred_marks.mark(18, 8, 8);
        let deferred_marks = Arc::new(deferred_marks);
        let mut ticks = BTreeMap::new();
        for pos in [first, second] {
            let block_tick = SavedTick {
                kind: "minecraft:stone".into(),
                position: [18, 8, 8],
                delay: 7,
                priority: -1,
            };
            let fluid_tick = SavedTick {
                kind: "minecraft:water".into(),
                position: [18, 8, 8],
                delay: 8,
                priority: 1,
            };
            ticks.insert(
                pos,
                ConvertedChunkTicks {
                    blocks: ChunkTicks::from_saved(
                        pos,
                        if pos == second {
                            vec![block_tick.clone(), block_tick]
                        } else {
                            vec![]
                        },
                    )?,
                    fluids: ChunkTicks::from_saved(
                        pos,
                        if pos == second {
                            vec![fluid_tick]
                        } else {
                            vec![]
                        },
                    )?,
                },
            );
        }
        let region = ConvertedPostprocessingRegion {
            tasks: BTreeMap::from([
                (first, PostprocessingTask::new(Arc::new(marks), first)),
                (
                    second,
                    PostprocessingTask::new(Arc::clone(&deferred_marks), second),
                ),
            ]),
            ticks: RegionTicks::new(ticks, 100, 0)?,
        };
        let bounds = HeightBounds {
            min_y: 0,
            max_y: 16,
        };
        let surface = [16; 256];
        let original_maps = native_persistence::heightmap::encode_generated_heightmaps(
            bounds,
            &native_persistence::heightmap::GeneratedHeightmaps {
                world_surface: Some(&surface),
                ..Default::default()
            },
        )?;
        let maps = FullHeightmaps::from_converted(
            bounds,
            &generated_full_heightmaps(bounds, &original_maps)?,
        )?;
        let tags = CapturedPostprocessingTags::load(&mut resources, &ids)?;
        let mut initial = GeneratedPostprocessing::new(
            terrain.snapshot(),
            0,
            16,
            region,
            None,
            tags.mushroom.clone(),
            BTreeMap::from([(first, maps.clone()), (second, maps.clone())]),
            Some(Arc::clone(&tags.heightmaps)),
        );
        tags.apply(&mut initial);
        let entities = [first, second]
            .into_iter()
            .map(|pos| {
                let mut pending = PendingPositions::default();
                let mut values = Vec::new();
                if pos == second {
                    let position = [17, 2, 1];
                    pending.insert(position);
                    values.push(Tag::Compound(vec![
                        ("id".into(), Tag::String("DUMMY".into())),
                        ("x".into(), Tag::Int(position[0])),
                        ("y".into(), Tag::Int(position[1])),
                        ("z".into(), Tag::Int(position[2])),
                    ]));
                }
                Ok((
                    pos,
                    ConvertedBlockEntities::from_proto(
                        Tag::List {
                            element_type: TagType::Compound,
                            values,
                        },
                        None,
                        Some(&pending),
                    )?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        initial.set_block_entities(entities)?;
        initial.set_water_source_conversion(false)?;
        initial.select_initial_targets(BTreeSet::from([first]))?;
        assert_eq!(
            initial.try_poll(first, 64)?,
            PostprocessingAttempt::Progress { complete: true }
        );
        let mut unsupported = initial.clone();
        *unsupported.region.tasks.get_mut(&second).unwrap() =
            PostprocessingTask::new(Arc::clone(&deferred_marks), second).with_upgrade_ticks(
                super::super::postprocessing::UpgradeTicks {
                    blocks: vec![SavedTick {
                        kind: "minecraft:stone".into(),
                        position: [18, 8, 8],
                        delay: 1,
                        priority: 0,
                    }],
                    fluids: vec![],
                },
            )?;
        let unsupported = unsupported.finish()?;
        let error = terrain
            .captured_converted_chunk_preview(
                &unsupported,
                &engine,
                &registry,
                &ids,
                [first, second],
                || Ok(()),
            )
            .err()
            .context("unserialized upgrade ticks were accepted")?;
        assert!(error.to_string().contains("deferred upgrade ticks"));
        assert_eq!(
            unsupported.deferred_chunks().collect::<Vec<_>>(),
            vec![second]
        );
        let mut expected_light = None;
        for drain in [false, true] {
            let mut original = initial.clone();
            original
                .light_checks
                .push(BlockPosition { x: 8, y: 8, z: 8 });
            if drain {
                assert!(terrain.drain_captured_postprocessing_light(
                    &mut original,
                    &engine,
                    &registry
                )?);
            }
            let mut completed = original.finish()?;
            let original_ticks = completed.ticks().activated_snapshot();
            for invalid in [
                vec![],
                vec![first],
                vec![first, first, second],
                vec![first, second, ChunkPos { x: 9, z: 9 }],
            ] {
                assert!(
                    terrain
                        .captured_converted_chunk_preview(
                            &completed,
                            &engine,
                            &registry,
                            &ids,
                            invalid,
                            || Ok(()),
                        )
                        .is_err()
                );
            }
            let mut checks = 0;
            let cancelled = terrain.captured_converted_chunk_preview(
                &completed,
                &engine,
                &registry,
                &ids,
                [first, second],
                || {
                    checks += 1;
                    if checks == 6 {
                        anyhow::bail!("injected preview cancellation");
                    }
                    Ok(())
                },
            );
            assert!(
                cancelled
                    .err()
                    .context("cancelled preview succeeded")?
                    .to_string()
                    .contains("injected preview cancellation")
            );
            assert_eq!(completed.ticks().activated_snapshot(), original_ticks);
            assert_eq!(
                completed.deferred_chunks().collect::<Vec<_>>(),
                vec![second]
            );
            assert!(completed.block_entity_data(second).is_err());
            let converted = terrain.captured_converted_chunk_preview(
                &completed,
                &engine,
                &registry,
                &ids,
                [first, second],
                || Ok(()),
            )?;
            assert!(converted.matches_source(&completed));
            terrain.validate_captured_converted_preview(&completed, &converted)?;
            assert_eq!(converted.chunks().len(), 2);
            assert!(converted.chunks()[&first].deferred_postprocessing.is_none());
            let deferred = &converted.chunks()[&second];
            let marks = native_persistence::postprocessing::decode(
                deferred.deferred_postprocessing.as_ref().unwrap(),
                0,
                16,
            )?;
            assert_eq!(&marks, deferred_marks.as_ref());
            assert_eq!(deferred.data.heightmaps, maps.to_tag()?);
            let Tag::List { values: blocks, .. } = &deferred.data.block_ticks else {
                unreachable!()
            };
            assert_eq!(blocks.len(), 2);
            assert_eq!(blocks[0], blocks[1]);
            assert_eq!(
                blocks[0].get("i"),
                Some(&Tag::String("minecraft:stone".into()))
            );
            assert_eq!(blocks[0].get("t"), Some(&Tag::Int(7)));
            let Tag::List { values: fluids, .. } = &deferred.data.fluid_ticks else {
                unreachable!()
            };
            assert_eq!(fluids.len(), 1);
            assert_eq!(
                fluids[0].get("i"),
                Some(&Tag::String("minecraft:water".into()))
            );
            assert_eq!(fluids[0].get("t"), Some(&Tag::Int(8)));
            let Tag::List {
                values: entities, ..
            } = &deferred.data.block_entities
            else {
                unreachable!()
            };
            assert_eq!(entities.len(), 1);
            assert_eq!(
                entities[0].get("id"),
                Some(&Tag::String("minecraft:chest".into()))
            );
            assert_eq!(entities[0].get("keepPacked"), Some(&Tag::Byte(0)));
            let converted_light = terrain.captured_converted_light_snapshot(
                &completed,
                &converted,
                &engine,
                &registry,
                [first, second],
            )?;
            assert!(converted_light.has_block_channel());
            assert!(converted_light.expanded_section(second, 0).is_some());
            assert!(
                terrain
                    .captured_converted_chunk_preview(
                        &completed,
                        &engine,
                        &registry,
                        &BTreeSet::new(),
                        [first, second],
                        || Ok(()),
                    )
                    .is_err()
            );
            assert_eq!(completed.ticks().activated_snapshot(), original_ticks);
            let data =
                terrain.captured_postprocessed_chunk_data(&completed, &registry, &ids, [first])?;
            let chunk = &data[&first];
            assert_eq!(chunk.heightmaps, maps.to_tag()?);
            let Tag::List {
                values: block_ticks,
                ..
            } = &chunk.block_ticks
            else {
                unreachable!()
            };
            assert_eq!(block_ticks.len(), 1);
            assert_eq!(
                block_ticks[0].get("i"),
                Some(&Tag::String("minecraft:sand".into()))
            );
            assert_eq!(block_ticks[0].get("t"), Some(&Tag::Int(2)));
            assert!(matches!(&chunk.fluid_ticks, Tag::List { values, .. } if values.is_empty()));
            assert!(matches!(&chunk.block_entities, Tag::List { values, .. } if values.is_empty()));
            let poi = terrain.captured_postprocessed_missing_poi_snapshot(
                &completed,
                &registry,
                [first],
            )?;
            let mut with_generation_poi = terrain.clone();
            Arc::make_mut(&mut with_generation_poi.generated_poi_changes).insert(
                first,
                Arc::new(vec![native_persistence::poi::PoiBlockChange {
                    position: [1, 2, 1],
                    expected: BlockState {
                        name: "minecraft:stone".into(),
                        properties: BTreeMap::new(),
                    },
                    replacement: completed.world.block(1, 2, 1).unwrap().clone(),
                }]),
            );
            let error = with_generation_poi
                .captured_postprocessed_missing_poi_snapshot(&completed, &registry, [first])
                .unwrap_err();
            assert!(format!("{error:#}").contains("generation POI changes"));
            let document = poi[&first].clone().context("barrel POI missing")?;
            let decoded = native_persistence::world::SavedPoiChunk::from_document(
                document,
                native_persistence::world::ChunkPos { x: 0, z: 0 },
            )?;
            assert_eq!(decoded.sections[&0].records.len(), 1);
            assert_eq!(decoded.sections[&0].records[0].position, [1, 2, 1]);
            assert!(
                decoded.sections[&0].records[0]
                    .type_id
                    .matches("minecraft:fisherman")
            );
            let converted_poi = terrain.captured_converted_missing_poi_snapshot(
                &completed,
                &converted,
                &registry,
                [first, second],
            )?;
            assert_eq!(converted_poi[&first], poi[&first]);
            assert!(converted_poi[&second].is_none());
            let empty_poi = native_persistence::world::SavedPoiChunk::from_document(
                native_persistence::nbt::NamedTag {
                    name: "".into(),
                    value: Tag::Compound(vec![
                        ("DataVersion".into(), Tag::Int(5023)),
                        ("Sections".into(), Tag::Compound(vec![])),
                    ]),
                },
                native_persistence::world::ChunkPos { x: 1, z: 0 },
            )?;
            let converted_existing = terrain.captured_converted_existing_poi_snapshot(
                &completed,
                &converted,
                &registry,
                [(first, &decoded), (second, &empty_poi)],
                |kind| {
                    ensure!(kind.matches("minecraft:fisherman"), "unknown POI type");
                    Ok(())
                },
            )?;
            assert_eq!(converted_existing[&first], *decoded.document);
            assert!(converted_existing.contains_key(&second));
            assert!(
                terrain
                    .captured_converted_missing_poi_snapshot(
                        &completed,
                        &converted,
                        &registry,
                        [second, second],
                    )
                    .is_err()
            );
            assert!(
                terrain
                    .captured_converted_existing_poi_snapshot(
                        &completed,
                        &converted,
                        &registry,
                        [(first, &decoded), (first, &decoded)],
                        |_| Ok(()),
                    )
                    .is_err()
            );
            let existing = terrain.captured_postprocessed_existing_poi_snapshot(
                &completed,
                &registry,
                [(first, &decoded)],
                |kind| {
                    ensure!(kind.matches("minecraft:fisherman"), "unknown POI type");
                    Ok(())
                },
            )?;
            assert_eq!(existing[&first], *decoded.document);
            assert!(
                terrain
                    .captured_postprocessed_existing_poi_snapshot(
                        &completed,
                        &registry,
                        [(first, &decoded)],
                        |_| anyhow::bail!("unknown POI type"),
                    )
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_existing_poi_snapshot(
                        &completed,
                        &registry,
                        [(first, &decoded), (first, &decoded)],
                        |_| Ok(()),
                    )
                    .is_err()
            );
            assert!(
                with_generation_poi
                    .captured_postprocessed_existing_poi_snapshot(
                        &completed,
                        &registry,
                        [(first, &decoded)],
                        |_| Ok(()),
                    )
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_missing_poi_snapshot(&completed, &registry, [second])
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_missing_poi_snapshot(
                        &completed,
                        &registry,
                        [first, first]
                    )
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_missing_poi_snapshot(&completed, &registry, [])
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_chunk_data(&completed, &registry, &ids, [second])
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_chunk_data(&completed, &registry, &ids, [first, first])
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_chunk_data(
                        &completed,
                        &registry,
                        &BTreeSet::new(),
                        [first]
                    )
                    .is_err()
            );
            let preview = terrain.captured_postprocessed_light_snapshot(
                &completed,
                &engine,
                &registry,
                [first],
            )?;
            if let Some(previous) = &expected_light {
                assert_eq!(preview.same_complete_column(previous, first), Some(true));
            } else {
                expected_light = Some(preview);
            }
            assert!(
                terrain
                    .captured_postprocessed_light_snapshot(&completed, &engine, &registry, [second])
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_light_snapshot(
                        &completed,
                        &engine,
                        &registry,
                        [first, first]
                    )
                    .is_err()
            );
            let prior_ticks = completed.ticks().chunk(first).unwrap().blocks.pack(100);
            assert_eq!(prior_ticks.len(), 1);
            assert_eq!(prior_ticks[0].kind, "minecraft:sand");
            let mut resumed =
                terrain.resume_captured_postprocessing(&registry, &engine, &completed)?;
            assert_eq!(resumed.light_checkpoint.is_some(), drain);
            resumed.request_converted_chunk(second)?;
            assert_eq!(
                resumed.try_poll(second, 64)?,
                PostprocessingAttempt::Progress { complete: true }
            );
            let result = resumed.finish()?;
            assert_eq!(result.chunks, BTreeSet::from([first, second]));
            let resumed_poi = terrain.captured_postprocessed_missing_poi_snapshot(
                &result,
                &registry,
                [first, second],
            )?;
            assert_eq!(resumed_poi[&first], poi[&first]);
            assert!(resumed_poi[&second].is_none());
            assert!(Arc::ptr_eq(
                completed.snow_tags.as_ref().context("snow tags missing")?,
                result
                    .snow_tags
                    .as_ref()
                    .context("resumed snow tags missing")?,
            ));
            assert_eq!(
                result.ticks().chunk(first).unwrap().blocks.pack(100),
                prior_ticks
            );
            assert_eq!(completed.chunks, BTreeSet::from([first]));
            assert_eq!(
                completed.deferred_chunks().collect::<Vec<_>>(),
                vec![second]
            );
            completed.edits.push(BlockPosition { x: 8, y: 8, z: 8 });
            assert!(
                terrain
                    .validate_captured_converted_preview(&completed, &converted)
                    .is_err()
            );
            assert!(
                terrain
                    .captured_converted_missing_poi_snapshot(
                        &completed,
                        &converted,
                        &registry,
                        [second],
                    )
                    .is_err()
            );
            assert!(
                terrain
                    .captured_converted_light_snapshot(
                        &completed,
                        &converted,
                        &engine,
                        &registry,
                        [first, second],
                    )
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_missing_poi_snapshot(&completed, &registry, [first])
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_chunk_data(&completed, &registry, &ids, [first])
                    .is_err()
            );
            assert!(
                terrain
                    .captured_postprocessed_light_snapshot(&completed, &engine, &registry, [first])
                    .is_err()
            );
            assert!(
                terrain
                    .resume_captured_postprocessing(&registry, &engine, &completed)
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn captured_light_checks_keep_checkpoint_and_reject_bad_inputs() -> Result<()> {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let pos = ChunkPos { x: 0, z: 0 };
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:spawn".into()),
                block_light_correct: false,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(Box::new([air; BLOCK_COUNT])),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        let terrain = CarvedTerrainWorld::new(MaterializedTerrain {
            world,
            position: pos,
            seed: 42,
            min_y: 0,
            height: 16,
            postprocessing: Arc::from(vec![false; BLOCK_COUNT]),
            noise_postprocessing: None,
            surface_postprocessing: None,
            carver_postprocessing: None,
        });
        let engine =
            StagedGenerationLightEngine::new(FreshGenerationLightTracker::new(&terrain, false)?);
        let region = ConvertedPostprocessingRegion {
            tasks: BTreeMap::new(),
            ticks: super::super::chunk_ticks::RegionTicks::new(BTreeMap::new(), 0, 0)?,
        };
        let mut stage = GeneratedPostprocessing::new(
            terrain.snapshot(),
            0,
            16,
            region,
            None,
            None,
            BTreeMap::new(),
            None,
        );
        assert!(!terrain.drain_captured_postprocessing_light(&mut stage, &engine, &registry)?);
        stage.light_checks.push(BlockPosition { x: 8, y: 8, z: 8 });
        assert!(terrain.drain_captured_postprocessing_light(&mut stage, &engine, &registry)?);
        let checkpoint = stage
            .light_checkpoint
            .as_ref()
            .context("checkpoint missing")?;
        assert_eq!(checkpoint.drained_checks, 1);
        let neighbor = ChunkPos { x: 3, z: 0 };
        let extended = terrain.captured_postprocessing_light_input(
            &engine,
            &registry,
            Some(checkpoint),
            BTreeSet::from([pos, neighbor]),
        )?;
        assert_eq!(
            checkpoint.visible.same_complete_column(&extended, pos),
            Some(true)
        );
        assert!(extended.complete_column(neighbor).is_some());
        assert!(!terrain.drain_captured_postprocessing_light(&mut stage, &engine, &registry)?);
        stage.light_checks.push(BlockPosition { x: 8, y: 16, z: 8 });
        assert!(
            terrain
                .drain_captured_postprocessing_light(&mut stage, &engine, &registry)
                .is_err()
        );
        assert_eq!(stage.light_checkpoint.as_ref().unwrap().drained_checks, 1);
        assert!(
            terrain
                .drain_captured_postprocessing_light(&mut stage, &engine, &registry)
                .is_err()
        );
        Ok(())
    }
}
