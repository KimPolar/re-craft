//! Resumable execution of Java 26.3's natural spawning for one chunk.
//!
//! The category list is the selection made before the chunk loop. Local caps
//! are checked again for each category, after any earlier spawn has updated
//! the world's cap state.

use anyhow::{Result, bail, ensure};
use native_core::random::LegacyRandom;
use native_resources::entity_category::EntityCategory;
use native_world::loaded::ChunkPos;

use crate::{
    natural_spawn::{CATEGORIES, sample_position},
    natural_spawn_attempt::{NaturalSpawnAttempt, NaturalSpawnProgress, NaturalSpawnWorld},
};

/// The caller must supply the current chunk, heightmap and local mob caps.
/// Unavailable or unsupported state must be returned as an error.
pub trait NaturalSpawnChunkWorld: NaturalSpawnWorld {
    fn local_cap_allows(&mut self, category: EntityCategory, chunk: ChunkPos) -> Result<bool>;
    fn min_y(&self) -> i32;
    /// Java's WORLD_SURFACE highest block at the absolute coordinates.
    fn world_surface_height(&mut self, chunk: ChunkPos, x: i32, z: i32) -> Result<i32>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NaturalSpawnChunkProgress {
    Pending,
    Finished { spawned: usize },
}

/// Stores the tick's at-most-seven categories inline, without heap allocation.
/// The same world and level RNG must be retained without interleaved tick work
/// until the chunk finishes.
pub struct NaturalSpawnChunk<G> {
    chunk: ChunkPos,
    categories: [EntityCategory; CATEGORIES.len()],
    category_count: usize,
    next_category: usize,
    attempt: Option<NaturalSpawnAttempt<G>>,
    spawned: usize,
    failed: bool,
}

impl<G> NaturalSpawnChunk<G> {
    pub fn new(chunk: ChunkPos, categories: &[EntityCategory]) -> Result<Self> {
        ensure!(
            categories.len() <= CATEGORIES.len(),
            "too many natural spawn categories"
        );
        let mut selection = [EntityCategory::Misc; CATEGORIES.len()];
        selection[..categories.len()].copy_from_slice(categories);
        Ok(Self {
            chunk,
            categories: selection,
            category_count: categories.len(),
            next_category: 0,
            attempt: None,
            spawned: 0,
            failed: false,
        })
    }

    /// Execute at most `budget` bounded transitions. A callback error makes
    /// the chunk terminal because it may already have consumed RNG or changed
    /// world state; retrying the same chunk would not reproduce Java's tick.
    pub fn advance<W: NaturalSpawnChunkWorld<Group = G>>(
        &mut self,
        world: &mut W,
        random: &mut LegacyRandom,
        budget: usize,
    ) -> Result<NaturalSpawnChunkProgress> {
        if self.failed {
            bail!("natural spawn chunk has already failed");
        }
        for _ in 0..budget {
            if self.is_finished() {
                break;
            }
            if let Err(error) = self.step(world, random) {
                self.failed = true;
                return Err(error);
            }
        }
        Ok(if self.is_finished() {
            NaturalSpawnChunkProgress::Finished {
                spawned: self.spawned,
            }
        } else {
            NaturalSpawnChunkProgress::Pending
        })
    }

    fn is_finished(&self) -> bool {
        self.next_category == self.category_count && self.attempt.is_none()
    }

    fn step<W: NaturalSpawnChunkWorld<Group = G>>(
        &mut self,
        world: &mut W,
        random: &mut LegacyRandom,
    ) -> Result<()> {
        if let Some(attempt) = &mut self.attempt {
            if let NaturalSpawnProgress::Finished { spawned } = attempt.advance(world, random, 1)? {
                self.spawned += spawned as usize;
                self.attempt = None;
            }
            return Ok(());
        }

        let category = self.categories[self.next_category];
        self.next_category += 1;
        if world.local_cap_allows(category, self.chunk)? {
            let min_y = world.min_y();
            let initial = sample_position(random, self.chunk, min_y, |x, z| {
                world.world_surface_height(self.chunk, x, z)
            })?;
            if initial.y >= min_y.wrapping_add(1) {
                self.attempt = Some(NaturalSpawnAttempt::new(category, self.chunk, initial));
            }
        }
        Ok(())
    }
}
