//! Validate a holder's saved source without requiring a simulation tick.

use std::{collections::BTreeSet, sync::Arc};

use anyhow::{Context, Result, ensure};
use native_persistence::{save::WorldReadStamp, world::DimensionId};
use native_world::{
    block_light::LightBounds,
    generation_light::{QueuedLightEvent, QueuedSectionLightTracker},
    loaded::{Chunk, ChunkPos, World},
};

use super::LoadedSession;

/// Shared block data captured when the holder starts INITIALIZE_LIGHT. The
/// session must revalidate it at each actual light-queue phase.
pub(crate) struct SavedHolderLightInput {
    session: Arc<()>,
    position: ChunkPos,
    source: [u8; 32],
    chunk: Arc<Chunk>,
    world: World,
    registered: Arc<BTreeSet<String>>,
    bounds: LightBounds,
    has_sky: bool,
}

impl SavedHolderLightInput {
    pub(crate) fn position(&self) -> ChunkPos {
        self.position
    }

    pub(crate) fn is_lighted(&self) -> bool {
        self.chunk.block_light_correct
    }

    pub(crate) fn initialization_events(&self) -> Result<Vec<QueuedLightEvent>> {
        QueuedSectionLightTracker::initialization_events(
            &self.world,
            self.position,
            self.bounds,
            |state| {
                if !self.registered.contains(&state.name) {
                    return None;
                }
                let air = matches!(
                    state.name.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                );
                (!air || state.properties.is_empty()).then_some(air)
            },
        )
        .context("saved light sections are incomplete or unsupported")
    }

    pub(crate) fn sky_sources(&self) -> Result<Option<Arc<[i32; 256]>>> {
        if !self.has_sky {
            return Ok(None);
        }
        Ok(Some(Arc::from(
            native_world::sky_light::generated_chunk_sky_sources(
                &self.world,
                self.bounds,
                self.position,
            )
            .context("saved light sky sources are incomplete or unsupported")?,
        )))
    }
}

impl LoadedSession {
    /// Capture only one shared chunk and its registries; do not pin a whole
    /// world snapshot while the light task waits in the dispatcher.
    pub(crate) fn capture_saved_holder_light_input(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        position: ChunkPos,
        source: [u8; 32],
    ) -> Result<SavedHolderLightInput> {
        ensure!(
            self.saved_full_chunk_attached(stamp, dimension, position, source)?
                && !self.incoming.iter().any(|entry| entry.pos == position),
            "saved light initialization needs the attached FULL chunk"
        );
        let chunk = self
            .world
            .chunks
            .get(&position)
            .or_else(|| self.parked_chunks.get(&position))
            .context("saved light chunk is missing")?;
        let registered = self
            .vanilla_block_ids
            .as_ref()
            .context("saved light block registry is not installed")?;
        let (bounds, has_sky) = self.saved_holder_light_configuration()?;
        let mut world = World::new(self.world.dimension.clone());
        ensure!(
            world.adopt_registries_snapshot(&self.world.registries_snapshot()),
            "saved light registries cannot be captured"
        );
        world.chunks.insert(position, Arc::clone(chunk));
        Ok(SavedHolderLightInput {
            session: Arc::clone(&self.generation_identity),
            position,
            source,
            chunk: Arc::clone(chunk),
            world,
            registered: Arc::clone(registered),
            bounds,
            has_sky,
        })
    }

    /// The old shared chunk must still be live at the actual queue phase;
    /// reloading or editing it cannot reuse a stale initialization result.
    pub(crate) fn verify_saved_holder_light_input(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        input: &SavedHolderLightInput,
    ) -> Result<()> {
        self.validate_saved_holder_world(stamp, dimension)?;
        let current = self
            .world
            .chunks
            .get(&input.position)
            .or_else(|| self.parked_chunks.get(&input.position));
        ensure!(
            Arc::ptr_eq(&self.generation_identity, &input.session)
                && current.is_some_and(|chunk| Arc::ptr_eq(chunk, &input.chunk))
                && self.world.state_registry_extends(&input.world)
                && self.world.saved_chunk_source(input.position) == Some(input.source)
                && self
                    .vanilla_block_ids
                    .as_ref()
                    .is_some_and(|ids| Arc::ptr_eq(ids, &input.registered))
                && self.saved_holder_light_configuration()? == (input.bounds, input.has_sky)
                && !self
                    .incoming
                    .iter()
                    .any(|entry| entry.pos == input.position),
            "saved light initialization input changed at {:?}",
            input.position
        );
        Ok(())
    }

    pub(crate) fn saved_holder_light_configuration(&self) -> Result<(LightBounds, bool)> {
        let bounds = LightBounds::new(self.bounds.min_y, self.bounds.max_y)
            .context("saved holder light bounds are unsupported")?;
        let has_sky = self
            .sky_lighting
            .capability()
            .context("saved holder skylight capability is unknown")?;
        Ok((bounds, has_sky))
    }

    /// Bind before any terrain can have reached a different light engine.
    pub(crate) fn fresh_saved_holder_light_configuration(&self) -> Result<(LightBounds, bool)> {
        ensure!(
            self.tick == 0
                && self.world.chunks.is_empty()
                && self.parked_chunks.is_empty()
                && self.incoming.is_empty()
                && self.block_edits.is_empty()
                && self.pending_light.is_empty()
                && self.sky_lighting.settled(),
            "saved light reader requires a fresh unloaded session"
        );
        self.saved_holder_light_configuration()
    }

    /// The owner still supplies the observed unload ordering. These checks
    /// reject a live or queued chunk and lighting changes this reader cannot
    /// account for before it allows the same saved data to be read again.
    pub(crate) fn saved_holder_light_unloaded(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        position: ChunkPos,
    ) -> Result<bool> {
        self.validate_saved_holder_world(stamp, dimension)?;
        Ok(!self.has_resident_or_parked_chunk(position)
            && !self.incoming.iter().any(|entry| entry.pos == position)
            && !self.block_edits.contains_key(&position)
            && self.world.block_edits_in_chunk(position).next().is_none()
            && self.pending_light.is_empty()
            && self.sky_lighting.settled())
    }

    /// A disk-backed holder can own its decoded source before the session
    /// attaches it. Existing and still-pending current-epoch chunks must not
    /// contradict that source. `false` means a candidate lacks enough proof;
    /// stale queued reads will be discarded by the normal streaming path.
    /// The caller must retain the matching world read lease while using this.
    pub(crate) fn saved_holder_source_compatible(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        position: ChunkPos,
        expected: [u8; 32],
    ) -> Result<bool> {
        self.validate_saved_holder_world(stamp, dimension)?;

        let matches_source = |world: &World| -> Result<bool> {
            ensure!(
                world.dimension == self.world.dimension,
                "saved holder source dimension differs"
            );
            let Some(chunk) = world.chunks.get(&position) else {
                return Ok(false);
            };
            if chunk.position != position || chunk.status.as_deref() != Some("minecraft:full") {
                return Ok(false);
            }
            let Some(actual) = world.saved_chunk_source(position) else {
                return Ok(false);
            };
            ensure!(
                actual == expected,
                "saved FULL chunk source differs at {position:?}"
            );
            Ok(true)
        };

        if let Some(chunk) = self
            .world
            .chunks
            .get(&position)
            .or_else(|| self.parked_chunks.get(&position))
        {
            if chunk.position != position || chunk.status.as_deref() != Some("minecraft:full") {
                return Ok(false);
            }
            let Some(actual) = self.world.saved_chunk_source(position) else {
                return Ok(false);
            };
            ensure!(
                actual == expected,
                "saved FULL chunk source differs at {position:?}"
            );
        }

        for incoming in self.incoming.iter().filter(|entry| entry.pos == position) {
            let Some(world) = &incoming.world else {
                continue;
            };
            match &incoming.stamp {
                Some(observed) if observed.same_revision(stamp) => {}
                Some(_) => continue,
                None => return Ok(false),
            }
            if !matches_source(world)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
