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
    /// Bind this observed revision to a reconstructed generation snapshot.
    /// Registered chunks and every active 3x3 input neighborhood must contain
    /// the same blocks; a deliberately cleared saved-light layer is allowed
    /// because the observed tracker remains authoritative. This does not prove
    /// that the caller observed all prior engine events.
    pub fn rebase_generation_terrain(&self, terrain: &CarvedTerrainWorld) -> Result<Self> {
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
            match (
                self.observed_world.chunks.get(&position),
                terrain.world.chunks.get(&position),
            ) {
                (None, None) => {}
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
