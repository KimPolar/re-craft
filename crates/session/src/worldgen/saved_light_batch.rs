//! Saved chunk loads that actually shared a light-engine update.

use std::{collections::BTreeSet, sync::Arc};

use anyhow::{Context, Result, ensure};
use native_world::{
    block_light::LightBounds,
    generation_light::{
        LightQueueTask, LightQueueView, QueuedSectionLightTracker, ThreadedSectionLightQueue,
    },
    loaded::{BlockState, ChunkPos, World},
};

use super::QueuedGenerationLightEngine;

// ThreadedLevelLightEngine.runUpdate processes at most this many submitted
// tasks, including both initialization and its post-update callback.
const JAVA_LIGHT_BATCH_SIZE: usize = 1_000;

impl QueuedGenerationLightEngine {
    /// Apply one explicitly observed, isolated Java light batch. All saved
    /// retain/queue tasks occur first, in `positions` order; the initialization
    /// tasks then run in that order before the same light update. Their
    /// post-update enable/retain callbacks run in the same order, followed by
    /// a second update. The caller must establish both actual drain boundaries
    /// and that no other light tasks or block checks participated.
    ///
    /// This is not inferred from chunk-arrival order. A different interleaving,
    /// a split at Java's task limit, or unknown prior history needs its own
    /// replay. Neither this operation nor its result authorizes saving a world.
    pub fn load_saved_world_batch(
        &mut self,
        world: &Arc<World>,
        positions: &[ChunkPos],
        mut is_air: impl FnMut(&BlockState) -> Option<bool>,
    ) -> Result<()> {
        ensure!(!positions.is_empty(), "saved light batch is empty");
        ensure!(
            positions.len() <= JAVA_LIGHT_BATCH_SIZE / 2,
            "saved light batch exceeds Java's task limit"
        );
        ensure!(world.dimension == self.dimension, "light world differs");
        let unique: BTreeSet<_> = positions.iter().copied().collect();
        ensure!(
            unique.len() == positions.len(),
            "duplicate saved light chunk"
        );

        // All arrivals are known, so compare the active neighborhoods once
        // instead of cloning and rechecking the world for every chunk.
        ensure!(
            world
                .registries_snapshot()
                .extends(&self.observed_world.registries_snapshot()),
            "saved light registries differ"
        );
        for &position in positions {
            let chunk = world
                .chunks
                .get(&position)
                .context("saved light chunk is missing")?;
            ensure!(
                chunk.position == position
                    && chunk.status.as_deref() == Some("minecraft:full")
                    && chunk.block_light_correct
                    && !world.missing_chunks.contains(&position),
                "saved light chunk is not a light-correct full chunk"
            );
            ensure!(
                !self.registered.contains_key(&position),
                "saved light chunk is already registered"
            );
            if let Some(previous) = self.observed_world.chunks.get(&position) {
                ensure!(
                    Arc::ptr_eq(previous, chunk),
                    "saved light arrival replaced an observed chunk"
                );
            }
        }
        self.validate_world_changes_from(
            &self.observed_world,
            world,
            |position| unique.contains(&position),
            |_| false,
        )?;

        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("light height overflow")?;
        let bounds = LightBounds::new(self.min_y, max_y).context("unsupported light bounds")?;
        let mut saved = Vec::new();
        let mut initialized = Vec::with_capacity(positions.len());
        let mut sky_sources = Vec::new();
        for &position in positions {
            saved.extend(
                QueuedSectionLightTracker::saved_chunk_events(
                    world,
                    position,
                    bounds,
                    self.has_skylight,
                )
                .context("saved light data is incomplete or unsupported")?,
            );
            initialized.push(
                QueuedSectionLightTracker::initialization_events(
                    world,
                    position,
                    bounds,
                    &mut is_air,
                )
                .context("saved light sections are incomplete or unsupported")?,
            );
            let sources = if self.has_skylight {
                Some(Arc::<[i32; 256]>::from(
                    native_world::sky_light::generated_chunk_sky_sources(world, bounds, position)
                        .context("saved sky sources are incomplete or unsupported")?,
                ))
            } else {
                None
            };
            sky_sources.push((position, sources));
        }
        let tasks = positions
            .len()
            .checked_mul(2)
            .and_then(|count| count.checked_add(saved.len()))
            .context("saved light task count overflow")?;
        ensure!(
            tasks <= JAVA_LIGHT_BATCH_SIZE,
            "saved light batch exceeds Java's task limit"
        );

        let mut tracker = self.tracker.clone();
        for &position in positions {
            tracker
                .cover_chunk_halo(position)
                .context("saved light halo is out of range")?;
            ensure!(
                !tracker.active_chunks().contains(&position)
                    && tracker.has_queued_data(position) == Some(false)
                    && tracker
                        .data_sections()
                        .range((position, i32::MIN)..=(position, i32::MAX))
                        .next()
                        .is_none(),
                "saved light chunk already has observed engine state"
            );
        }
        let mut queue = ThreadedSectionLightQueue::new(tracker);
        let mut completed = Vec::with_capacity(positions.len());
        let mut complete = |id, _view: LightQueueView<'_>| {
            completed.push(id);
            Some(())
        };
        for event in saved {
            queue
                .submit(LightQueueTask::PreEvent(event), &mut complete)
                .context("saved light task could not be delivered")?;
        }
        for (index, ((position, sources), events)) in
            sky_sources.iter().zip(initialized).enumerate()
        {
            queue
                .submit(LightQueueTask::PreUpdate(events), &mut complete)
                .context("saved light initialization could not be delivered")?;
            queue
                .submit(
                    LightQueueTask::PostInitialize {
                        position: *position,
                        is_lighted: true,
                        highest_source_y: sources
                            .as_ref()
                            .map(|heights| *heights.iter().max().expect("256 sky heights")),
                        completion: u64::try_from(index)
                            .context("light callback index overflow")?,
                    },
                    &mut complete,
                )
                .context("saved light callback could not be delivered")?;
        }
        if queue.pending_tasks() != 0 {
            queue
                .run_update(&mut complete)
                .context("saved light batch could not be drained")?;
        }
        ensure!(
            queue.has_deferred_changes(),
            "saved light callbacks did not run"
        );
        queue
            .run_update(&mut complete)
            .context("saved light callback changes could not be drained")?;
        drop(complete);
        ensure!(
            completed.iter().copied().eq(0..positions.len() as u64),
            "saved light callback order differs"
        );
        let tracker = queue
            .try_into_tracker()
            .map_err(|_| anyhow::anyhow!("saved light queue is not fully drained"))?;

        self.tracker = tracker;
        self.observed_world = Arc::clone(world);
        for (position, sources) in sky_sources {
            self.registered
                .insert(position, Arc::clone(&world.chunks[&position]));
            if let Some(sources) = sources {
                self.sky_sources.insert(position, sources);
            }
        }
        Ok(())
    }
}
