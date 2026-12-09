//! Continue an observed saved light engine through ordered live block edits.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use native_world::{
    block_light::{LightBounds, skips_light_check_for_edit},
    generation_light::QueuedLightEvent,
    loaded::{BlockState, BlockStateId, Chunk, ChunkPos, World},
    sky_light::SkyColumn,
};

use super::{CarvedTerrainWorld, QueuedGenerationLightEngine, unchanged_chunk_light_storage};

/// One block mutation in the order in which it reached the light engine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedLightEdit {
    pub position: [i32; 3],
    pub before: BlockState,
    pub after: BlockState,
}

impl QueuedGenerationLightEngine {
    /// Adopt a session's published light arrays only when the previously
    /// replayed engine produced the same storage for every changed layer.
    /// Failure leaves the engine and its registration history untouched.
    pub(crate) fn adopt_observed_light_storage(
        &mut self,
        before: &Arc<World>,
        after: &Arc<World>,
        channel: native_world::generation_light::LightChannel,
        positions: &BTreeSet<ChunkPos>,
    ) -> Result<()> {
        use native_world::generation_light::LightChannel;

        self.verify_world(before)?;
        ensure!(
            before.dimension == after.dimension
                && after.state_registry_extends(before)
                && before.chunks.len() == after.chunks.len(),
            "published light world differs"
        );
        for (position, chunk) in &before.chunks {
            if !positions.contains(position) {
                ensure!(
                    after
                        .chunks
                        .get(position)
                        .is_some_and(|current| Arc::ptr_eq(chunk, current)),
                    "unobserved chunk change during light publication"
                );
            }
        }
        let snapshot = self.tracker.snapshot();
        ensure!(
            match channel {
                LightChannel::Block => snapshot.has_block_channel(),
                LightChannel::Sky => snapshot.has_sky_channel(),
            },
            "published light channel is disabled"
        );
        for position in positions {
            let old = before
                .chunks
                .get(position)
                .context("light source chunk is missing")?;
            let new = after
                .chunks
                .get(position)
                .context("published light chunk is missing")?;
            ensure!(
                old.position == *position
                    && new.position == *position
                    && old.status == new.status
                    && old.block_light_correct == new.block_light_correct,
                "published light chunk metadata differs"
            );
            let column = snapshot
                .complete_column(*position)
                .context("published light column is not observed")?;
            let sections: BTreeSet<_> = old
                .sections
                .keys()
                .chain(new.sections.keys())
                .copied()
                .collect();
            for y in sections {
                let left = old.sections.get(&y);
                let right = new.sections.get(&y);
                if left.zip(right).is_some_and(|(a, b)| Arc::ptr_eq(a, b)) {
                    continue;
                }
                ensure!(
                    left.and_then(|section| section.blocks.as_ref())
                        == right.and_then(|section| section.blocks.as_ref())
                        && left.and_then(|section| section.biomes.as_ref())
                            == right.and_then(|section| section.biomes.as_ref()),
                    "published light changed terrain at {position:?}, section {y}"
                );
                let old_block = left.and_then(|section| section.block_light.as_deref());
                let new_block = right.and_then(|section| section.block_light.as_deref());
                let old_sky = left.and_then(|section| section.sky_light.as_deref());
                let new_sky = right.and_then(|section| section.sky_light.as_deref());
                let (previous, published, visible) = match channel {
                    LightChannel::Block => {
                        ensure!(old_sky == new_sky, "block light changed sky storage");
                        (
                            old_block,
                            new_block,
                            column.block_layers().get(&i32::from(y)),
                        )
                    }
                    LightChannel::Sky => {
                        ensure!(old_block == new_block, "sky light changed block storage");
                        (old_sky, new_sky, column.sky_layers().get(&i32::from(y)))
                    }
                };
                if previous != published {
                    let min_section = self
                        .min_y
                        .div_euclid(16)
                        .checked_sub(1)
                        .context("light section underflow")?;
                    let max_section = self
                        .min_y
                        .checked_add(self.height)
                        .context("light height overflow")?
                        .div_euclid(16);
                    ensure!(
                        (min_section..=max_section).contains(&i32::from(y)),
                        "published light section is outside dimension bounds"
                    );
                    let matches = match (channel, published, visible) {
                        (_, Some(actual), Some(expected)) => actual == expected.as_ref(),
                        (LightChannel::Block, Some(actual), None) => {
                            actual.iter().all(|&byte| byte == 0)
                        }
                        (LightChannel::Block, None, Some(expected)) => {
                            new.block_light_correct && expected.iter().all(|&byte| byte == 0)
                        }
                        (LightChannel::Block, None, None) => new.block_light_correct,
                        (LightChannel::Sky, Some(actual), None) => {
                            if let Some((_, above)) =
                                column.sky_layers().range(i32::from(y)..).next()
                            {
                                actual
                                    .chunks_exact(native_world::loaded::LIGHT_BYTES / 16)
                                    .all(|slice| {
                                        slice == &above[..native_world::loaded::LIGHT_BYTES / 16]
                                    })
                            } else {
                                actual.iter().all(|&byte| byte == 0xff)
                            }
                        }
                        (LightChannel::Sky, None, _) => false,
                    };
                    ensure!(
                        matches,
                        "published light differs from replay at {position:?}, section {y}"
                    );
                }
            }
        }
        self.observed_world = Arc::clone(after);
        for position in positions {
            if let Some(registered) = self.registered.get_mut(position) {
                *registered = Arc::clone(after.chunks.get(position).expect("checked chunk"));
            }
        }
        Ok(())
    }

    /// Bind this observed revision to a reconstructed generation snapshot.
    /// Registered chunks and every active 3x3 input neighborhood must contain
    /// the same blocks; a deliberately cleared saved-light layer is allowed
    /// because the observed tracker remains authoritative. This does not prove
    /// that the caller observed all prior engine events.
    pub fn rebase_generation_terrain(&self, terrain: &CarvedTerrainWorld) -> Result<Self> {
        self.rebase_generation_terrain_checked(terrain, &BTreeSet::new(), || Ok(()))
    }

    /// Attach newly generated, still-unlit terrain to a captured light input.
    /// The append proof preserves the previous terrain; the caller must also
    /// prove that every arrival was absent from the captured save and that no
    /// light task or drain was omitted since it arrived. Saved protochunks are
    /// not covered by this operation. Failure leaves the engine unchanged.
    pub fn rebase_after_unlit_terrain_append(
        &self,
        proof: &super::GeneratedTerrainAppendProof,
        before: &CarvedTerrainWorld,
        after: &CarvedTerrainWorld,
        arrivals: &BTreeSet<ChunkPos>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Self> {
        check()?;
        ensure!(
            Arc::ptr_eq(&proof.before, &before.world) && Arc::ptr_eq(&proof.after, &after.world),
            "terrain append light proof is stale"
        );
        self.verify_terrain(before)?;
        for position in arrivals {
            check()?;
            let chunk = after
                .world
                .chunks
                .get(position)
                .context("appended unlit chunk is missing")?;
            ensure!(
                !before.world.chunks.contains_key(position)
                    && !self.observed_world.chunks.contains_key(position)
                    && !self.registered.contains_key(position)
                    && !self.tracker.active_chunks().contains(position)
                    && !self.tracker.has_pending_saved_data(*position)
                    && !self.sky_sources.contains_key(position)
                    && chunk.position == *position
                    && chunk.status.as_deref() == Some("minecraft:terrain")
                    && !chunk.block_light_correct
                    && chunk.sections.values().all(|section| section.block_light.is_none()
                        && section.sky_light.is_none()),
                "appended chunk is loaded, lit, or has pending saved data at {position:?}"
            );
            if let Some(context) = &self.feature_context {
                ensure!(
                    !context.auxiliary.contains(position)
                        && !context.generation_world.chunks.contains_key(position),
                    "appended chunk conflicts with the saved light context"
                );
            }
        }
        let mut rebound = self.rebase_generation_terrain_checked(after, arrivals, &mut check)?;
        if !arrivals.is_empty() {
            let context =
                rebound
                    .feature_context
                    .get_or_insert_with(|| super::QueuedFeatureLightContext {
                        generation_world: Arc::clone(&before.world),
                        auxiliary: BTreeSet::new(),
                        unlit_arrivals: BTreeSet::new(),
                    });
            context.unlit_arrivals.extend(arrivals.iter().copied());
        }
        check()?;
        rebound.verify_terrain(after)?;
        Ok(rebound)
    }

    /// Continue the same observed engine across a validated private feature
    /// reconciliation. Its validated writes do not alter light behavior or
    /// section occupancy and do not enqueue a Java light check, so no light
    /// task is synthesized here.
    /// The caller must still prove the real feature and drain ordering.
    pub fn rebase_after_light_invariant_features(
        &self,
        proof: &super::GeneratedLightInvariantFeatureProof,
        before: &CarvedTerrainWorld,
        after: &CarvedTerrainWorld,
    ) -> Result<Self> {
        ensure!(
            Arc::ptr_eq(&proof.before, &before.world) && Arc::ptr_eq(&proof.after, &after.world),
            "feature light proof is stale"
        );
        self.verify_terrain(before)?;
        if let Some(context) = &self.feature_context {
            ensure!(
                context.auxiliary.is_disjoint(&proof.changed_protochunks),
                "feature changed an auxiliary saved-light chunk"
            );
        }
        // This also checks retained and queued saved-light history, which is
        // broader than the active-neighborhood check in verify_terrain.
        let mut rebound =
            self.rebase_generation_terrain_checked(before, &BTreeSet::new(), || Ok(()))?;
        rebound.observed_world = Arc::clone(&after.world);
        for (position, chunk) in &mut rebound.registered {
            *chunk = Arc::clone(
                after
                    .world
                    .chunks
                    .get(position)
                    .context("registered feature chunk is missing")?,
            );
        }
        rebound.verify_terrain(after)?;
        Ok(rebound)
    }

    /// Continue an observed revision across validated terrain-baseline writes
    /// that did not enqueue a light task. Light-changing baseline callbacks
    /// are limited to previously proven, uninitialized arrivals. Converted
    /// chunk writes and their pending light tasks remain in the separate
    /// postprocessing history and are not drained by this method.
    pub fn rebase_after_features_without_light_tasks(
        &self,
        proof: &super::GeneratedNoLightTaskFeatureProof,
        before: &CarvedTerrainWorld,
        after: &CarvedTerrainWorld,
    ) -> Result<Self> {
        ensure!(
            Arc::ptr_eq(&proof.before, &before.world) && Arc::ptr_eq(&proof.after, &after.world),
            "feature light proof is stale"
        );
        self.verify_terrain(before)?;
        if let Some(context) = &self.feature_context {
            ensure!(
                context.auxiliary.is_disjoint(&proof.changed_protochunks),
                "feature changed an auxiliary saved-light chunk"
            );
        }
        for position in &proof.unlit_callbacks {
            let context = self
                .feature_context
                .as_ref()
                .context("unlit feature light context is missing")?;
            ensure!(
                context.unlit_arrivals.contains(position)
                    && proof.changed_protochunks.contains(position)
                    && !self.registered.contains_key(position)
                    && !self.tracker.active_chunks().contains(position)
                    && !self.tracker.has_pending_saved_data(*position)
                    && !self.sky_sources.contains_key(position),
                "feature chunk is no longer an unlit light arrival"
            );
            for world in [&before.world, &after.world] {
                let chunk = world
                    .chunks
                    .get(position)
                    .context("unlit feature light chunk is missing")?;
                ensure!(
                    chunk.position == *position
                        && chunk.status.as_deref() == Some("minecraft:terrain")
                        && !chunk.block_light_correct
                        && chunk
                            .sections
                            .values()
                            .all(|section| section.block_light.is_none()
                                && section.sky_light.is_none()),
                    "feature chunk acquired saved light or a later status"
                );
            }
        }
        let mut rebound =
            self.rebase_generation_terrain_checked(before, &BTreeSet::new(), || Ok(()))?;
        rebound.observed_world = Arc::clone(&after.world);
        for (position, chunk) in &mut rebound.registered {
            *chunk = Arc::clone(
                after
                    .world
                    .chunks
                    .get(position)
                    .context("registered feature chunk is missing")?,
            );
        }
        rebound.verify_terrain(after)?;
        Ok(rebound)
    }

    /// Add the saved-world chunks needed by an observed light engine to a
    /// private generation snapshot. `unlit_arrivals` must contain only chunks
    /// proven absent from both the captured save and the observed world. The
    /// caller must establish that these chunks became available after the last
    /// observed drain and that no other light task was omitted. The returned
    /// context chunks are light inputs, not generation or publication results.
    /// Cancellation and validation failures leave both inputs unchanged.
    pub fn rebase_with_saved_light_context(
        &self,
        terrain: &CarvedTerrainWorld,
        unlit_arrivals: &BTreeSet<ChunkPos>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<(CarvedTerrainWorld, Self, BTreeSet<ChunkPos>)> {
        self.verify_complete_saved_world(&self.observed_world)?;
        ensure!(
            terrain.seed == self.seed
                && terrain.min_y == self.min_y
                && terrain.height == self.height
                && terrain.world.dimension == self.dimension,
            "generation light terrain differs"
        );
        for position in unlit_arrivals {
            check()?;
            let chunk = terrain
                .world
                .chunks
                .get(position)
                .context("unlit arrival is missing from generation terrain")?;
            ensure!(
                !self.observed_world.chunks.contains_key(position)
                    && !self.registered.contains_key(position)
                    && !self.tracker.active_chunks().contains(position)
                    && !self.tracker.has_pending_saved_data(*position)
                    && chunk.position == *position
                    && chunk.status.as_deref() == Some("minecraft:terrain")
                    && !chunk.block_light_correct
                    && chunk.sections.values().all(|section| section.block_light.is_none()
                        && section.sky_light.is_none()),
                "unlit arrival is loaded, lit, or has pending saved data at {position:?}"
            );
        }
        let mut result = terrain.clone();
        let mut context = BTreeSet::new();
        for position in self.observed_world.chunks.keys() {
            check()?;
            if !result.world.chunks.contains_key(position) {
                ensure!(
                    Arc::make_mut(&mut result.world)
                        .import_chunk(&self.observed_world, *position)
                        .context("cannot import saved light context")?,
                    "saved light context already exists"
                );
                context.insert(*position);
            }
        }
        let mut rebound =
            self.rebase_generation_terrain_checked(&result, unlit_arrivals, &mut check)?;
        if !context.is_empty() || !unlit_arrivals.is_empty() {
            ensure!(
                self.feature_context.is_none(),
                "saved light context is already attached"
            );
            rebound.feature_context = Some(super::QueuedFeatureLightContext {
                generation_world: Arc::clone(&terrain.world),
                auxiliary: context.clone(),
                unlit_arrivals: unlit_arrivals.clone(),
            });
        }
        check()?;
        Ok((result, rebound, context))
    }

    fn rebase_generation_terrain_checked(
        &self,
        terrain: &CarvedTerrainWorld,
        unlit_arrivals: &BTreeSet<ChunkPos>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Self> {
        ensure!(
            terrain.seed == self.seed
                && terrain.min_y == self.min_y
                && terrain.height == self.height
                && terrain.world.dimension == self.dimension,
            "generation light terrain differs"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let mut relevant: BTreeSet<_> = self.registered.keys().copied().collect();
        relevant.extend(self.tracker.saved_history_chunks());
        for &position in self.tracker.active_chunks() {
            extend_coverage(&mut relevant, position, 1)?;
        }
        for position in relevant {
            check()?;
            match (
                self.observed_world.chunks.get(&position),
                terrain.world.chunks.get(&position),
            ) {
                (None, None) => {}
                (None, Some(_)) if unlit_arrivals.contains(&position) => {}
                (Some(before), Some(after)) => {
                    ensure!(
                        same_blocks(
                            &self.observed_world,
                            &terrain.world,
                            before,
                            after,
                            self.min_y,
                            max_y
                        )?,
                        "generation light blocks changed at {position:?}"
                    );
                    ensure!(
                        unchanged_chunk_light_storage(before, after)
                            || (!after.block_light_correct
                                && after
                                    .sections
                                    .values()
                                    .all(|section| section.block_light.is_none()
                                        && section.sky_light.is_none())),
                        "generation light storage changed at {position:?}"
                    );
                }
                _ => anyhow::bail!("generation light neighborhood differs at {position:?}"),
            }
        }
        let mut rebound = self.clone();
        rebound.observed_world = Arc::clone(&terrain.world);
        for (position, chunk) in &mut rebound.registered {
            *chunk = Arc::clone(
                terrain
                    .world
                    .chunks
                    .get(position)
                    .context("registered generation chunk is missing")?,
            );
        }
        Ok(rebound)
    }

    /// Replay a drain using the generation registry's validated air states.
    pub fn apply_observed_edits_with_registry(
        &mut self,
        terrain: &CarvedTerrainWorld,
        edits: &[ObservedLightEdit],
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<()> {
        self.apply_observed_edits(terrain, edits, |state| {
            super::generated_state_is_air(registry, state)
        })
    }

    /// Replay all block writes in one actually observed light-engine drain.
    /// The caller must supply every preceding load, unload, edit and drain in
    /// order; equal final blocks alone cannot prove that history. Only writes
    /// to registered chunks are accepted. Failure leaves the engine intact.
    pub fn apply_observed_edits(
        &mut self,
        terrain: &CarvedTerrainWorld,
        edits: &[ObservedLightEdit],
        is_air: impl FnMut(&BlockState) -> Option<bool>,
    ) -> Result<()> {
        ensure!(
            terrain.seed == self.seed
                && terrain.min_y == self.min_y
                && terrain.height == self.height,
            "observed light terrain differs"
        );
        self.apply_observed_world_edits(&terrain.world, edits, is_air)
    }

    /// Replay one fully observed drain against a live world snapshot. The
    /// complete ordered history of prior loads, edits and drains is required.
    pub fn apply_observed_world_edits(
        &mut self,
        current: &Arc<World>,
        edits: &[ObservedLightEdit],
        mut is_air: impl FnMut(&BlockState) -> Option<bool>,
    ) -> Result<()> {
        ensure!(
            current.dimension == self.dimension,
            "observed light world differs"
        );
        // Shared chunks use IDs from the original append-only registry. Check
        // that lineage before comparing shared sections by pointer.
        ensure!(
            current.state_registry_extends(&self.observed_world),
            "observed light block registry changed"
        );
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = LightBounds::new(self.min_y, max_y).context("unsupported light bounds")?;
        let mut world = self.observed_world.as_ref().clone();
        let mut counts = BTreeMap::new();
        let mut known_air = BTreeMap::new();
        let mut sources = self.sky_sources.clone();
        let mut statuses = Vec::new();
        let mut checks = Vec::new();
        let mut coverage = BTreeSet::new();

        for edit in edits {
            let [x, y, z] = edit.position;
            ensure!(
                (self.min_y..max_y).contains(&y),
                "light edit is outside build bounds"
            );
            let chunk = ChunkPos {
                x: x.div_euclid(16),
                z: z.div_euclid(16),
            };
            ensure!(
                self.registered.contains_key(&chunk),
                "light edit chunk is not registered"
            );
            ensure!(
                world.block(x, y, z) == Some(&edit.before),
                "light edit source differs"
            );
            if edit.before == edit.after {
                continue;
            }
            let skip = skips_light_check_for_edit(&edit.before, &edit.after)
                .context("light edit check behavior is unsupported")?;
            let old_air = is_air(&edit.before).context("light edit source air state is unknown")?;
            let new_air =
                is_air(&edit.after).context("light edit replacement air state is unknown")?;
            let section_y = y.div_euclid(16);
            let key = (chunk, section_y);
            if !counts.contains_key(&key) {
                let count =
                    section_non_air_count(&world, chunk, section_y, &mut known_air, &mut is_air)?;
                ensure!(
                    self.tracker.data_sections().contains(&key) == (count != 0),
                    "observed light section status differs"
                );
                counts.insert(key, count);
            }
            let count = counts.get_mut(&key).expect("section count was inserted");
            let before_nonempty = *count != 0;
            if old_air != new_air {
                if old_air {
                    *count = count.checked_add(1).context("section count overflow")?;
                } else {
                    *count = count.checked_sub(1).context("section count underflow")?;
                }
            }
            let after_nonempty = *count != 0;
            let replacement = world.intern_state(edit.after.clone());
            ensure!(
                world.set_block_id(x, y, z, replacement)?,
                "light edit did not change the block"
            );

            if before_nonempty != after_nonempty {
                statuses.push(QueuedLightEvent::SectionStatus {
                    position: chunk,
                    section_y,
                    nonempty: after_nonempty,
                });
                extend_coverage(&mut coverage, chunk, 1)?;
            }
            if !skip {
                if self.has_skylight {
                    let heights = sources
                        .get_mut(&chunk)
                        .context("sky source chunk is missing")?;
                    let index = x.rem_euclid(16) as usize + z.rem_euclid(16) as usize * 16;
                    let mut column = SkyColumn::from_lowest_source(bounds, x, z, heights[index])
                        .context("sky source height is invalid")?;
                    column
                        .update(&world, y)
                        .context("sky source update is incomplete")?;
                    Arc::make_mut(heights)[index] = column.lowest_source_y();
                }
                checks.push(edit.position);
                extend_coverage(&mut coverage, chunk, 2)?;
            }
        }

        // An omitted update elsewhere in an active halo or registered chunk
        // must not be accepted as part of this drain. Net-zero omitted writes
        // are still the caller's responsibility to record.
        let mut relevant: BTreeSet<_> = self.registered.keys().copied().collect();
        for &position in self.tracker.active_chunks() {
            extend_coverage(&mut relevant, position, 1)?;
        }
        for position in relevant {
            match (world.chunks.get(&position), current.chunks.get(&position)) {
                (None, None) => {}
                (Some(expected), Some(actual)) => {
                    ensure!(
                        Arc::ptr_eq(expected, actual)
                            || (unchanged_chunk_light_storage(expected, actual)
                                && same_blocks(
                                    &world, current, expected, actual, self.min_y, max_y
                                )?),
                        "unobserved light input change at {position:?}"
                    );
                }
                _ => anyhow::bail!("unobserved light chunk arrival or removal at {position:?}"),
            }
        }

        let mut tracker = self.tracker.clone();
        tracker
            .cover_columns(coverage)
            .context("light edit coverage is invalid")?;
        tracker
            .apply_changes(&world, bounds, &statuses, &checks, &sources)
            .context("observed light drain is incomplete or unsupported")?;
        self.tracker = tracker;
        self.sky_sources = sources;
        self.observed_world = Arc::clone(current);
        for (position, chunk) in &mut self.registered {
            *chunk = Arc::clone(
                current
                    .chunks
                    .get(position)
                    .expect("registered chunk was checked"),
            );
        }
        Ok(())
    }
}

fn section_non_air_count(
    world: &World,
    position: ChunkPos,
    section_y: i32,
    known: &mut BTreeMap<BlockStateId, bool>,
    is_air: &mut impl FnMut(&BlockState) -> Option<bool>,
) -> Result<usize> {
    let section_y = i8::try_from(section_y).context("light section is out of range")?;
    let blocks = world
        .chunks
        .get(&position)
        .and_then(|chunk| chunk.sections.get(&section_y))
        .and_then(|section| section.blocks.as_ref())
        .context("light section block data is unavailable")?;
    let mut count = 0;
    for &id in blocks.iter() {
        let air = if let Some(&air) = known.get(&id) {
            air
        } else {
            let air = is_air(world.state(id).context("light block state is missing")?)
                .context("light block air state is unknown")?;
            known.insert(id, air);
            air
        };
        count += usize::from(!air);
    }
    Ok(count)
}

fn extend_coverage(
    positions: &mut BTreeSet<ChunkPos>,
    center: ChunkPos,
    radius: i32,
) -> Result<()> {
    for dz in -radius..=radius {
        for dx in -radius..=radius {
            positions.insert(ChunkPos {
                x: center.x.checked_add(dx).context("light X overflow")?,
                z: center.z.checked_add(dz).context("light Z overflow")?,
            });
        }
    }
    Ok(())
}

fn same_blocks(
    expected_world: &World,
    actual_world: &World,
    expected: &Chunk,
    actual: &Chunk,
    min_y: i32,
    max_y: i32,
) -> Result<bool> {
    if expected.position != actual.position || expected.status != actual.status {
        return Ok(false);
    }
    let shared_ids = actual_world.state_registry_extends(expected_world);
    let mut compared = BTreeMap::new();
    for y in min_y.div_euclid(16)..max_y.div_euclid(16) {
        let y = i8::try_from(y).context("light section is out of range")?;
        let (Some(before), Some(after)) = (expected.sections.get(&y), actual.sections.get(&y))
        else {
            return Ok(false);
        };
        if shared_ids && Arc::ptr_eq(before, after) {
            continue;
        }
        let (Some(before), Some(after)) = (&before.blocks, &after.blocks) else {
            return Ok(false);
        };
        for (&a, &b) in before.iter().zip(after.iter()) {
            if shared_ids && a == b {
                continue;
            }
            let equal = if let Some(&equal) = compared.get(&(a, b)) {
                equal
            } else {
                let equal = expected_world
                    .state(a)
                    .context("expected light state missing")?
                    == actual_world
                        .state(b)
                        .context("actual light state missing")?;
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
