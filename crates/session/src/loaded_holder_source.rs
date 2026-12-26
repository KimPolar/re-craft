//! Validate a holder's saved source without requiring a simulation tick.

use anyhow::{Result, ensure};
use native_persistence::{save::WorldReadStamp, world::DimensionId};
use native_world::loaded::{ChunkPos, World};

use super::LoadedSession;

impl LoadedSession {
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
