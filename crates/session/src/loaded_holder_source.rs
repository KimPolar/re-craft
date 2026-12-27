//! Validate a holder's saved source without requiring a simulation tick.

use anyhow::{Context, Result, ensure};
use native_persistence::{save::WorldReadStamp, world::DimensionId};
use native_world::{
    block_light::LightBounds,
    loaded::{ChunkPos, World},
};

use super::LoadedSession;

impl LoadedSession {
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
