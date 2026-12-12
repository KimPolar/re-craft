//! The ordered spawning-chunk pass within a Java 26.3 server tick.
//!
//! Category selection is fixed for the pass, but local caps and chunk
//! eligibility are checked against the current world for each chunk.

use anyhow::{Result, bail, ensure};
use native_core::random::{BlockRandomPosition, LegacyRandom};
use native_resources::entity_category::EntityCategory;
use native_world::loaded::ChunkPos;

use crate::{natural_spawn::CATEGORIES, simulation_player::PlayerSimulation};

/// Operations on the live world in Java's `tickSpawningChunk` order.
/// An implementation must fail if required world or entity state is unknown.
pub trait SpawningChunksWorld {
    type Attempt;

    fn enter_chunk(&mut self, chunk: ChunkPos) -> Result<()>;
    fn in_entity_ticking_range(&mut self, chunk: ChunkPos) -> Result<bool>;
    fn tick_thunder(
        &mut self,
        chunk: ChunkPos,
        random: &mut LegacyRandom,
        positions: &mut BlockRandomPosition,
    ) -> Result<()>;
    fn can_spawn_entities_in_chunk(&mut self, chunk: ChunkPos) -> Result<bool>;
    fn start_natural_spawn(
        &mut self,
        chunk: ChunkPos,
        categories: &[EntityCategory],
    ) -> Result<Self::Attempt>;
    /// Perform one bounded attempt transition and report whether it finished.
    fn advance_natural_spawn(
        &mut self,
        attempt: &mut Self::Attempt,
        random: &mut LegacyRandom,
    ) -> Result<bool>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpawningChunksProgress {
    Pending,
    Finished,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Shuffle,
    Chunk,
    Attempt,
    Finished,
    Failed,
}

/// Retains shuffled chunk and spawn-attempt state across bounded transitions.
/// `C` may own the chunks for a long-lived task or borrow an existing slice.
/// The world and both level RNGs must not be used by other tick work until the
/// pass finishes. A callback failure is terminal, including after a partial
/// world mutation or random draw.
pub struct SpawningChunks<C, A> {
    chunks: C,
    categories: [EntityCategory; CATEGORIES.len()],
    category_count: usize,
    next_chunk: usize,
    attempt: Option<A>,
    phase: Phase,
}

impl<C: AsRef<[ChunkPos]> + AsMut<[ChunkPos]>, A> SpawningChunks<C, A> {
    pub fn new(chunks: C, categories: &[EntityCategory]) -> Result<Self> {
        ensure!(
            categories.len() <= CATEGORIES.len(),
            "too many spawn categories"
        );
        let mut selection = [EntityCategory::Misc; CATEGORIES.len()];
        selection[..categories.len()].copy_from_slice(categories);
        Ok(Self {
            chunks,
            categories: selection,
            category_count: categories.len(),
            next_chunk: 0,
            attempt: None,
            phase: Phase::Shuffle,
        })
    }

    pub fn chunks(&self) -> &[ChunkPos] {
        self.chunks.as_ref()
    }

    pub fn advance<W: SpawningChunksWorld<Attempt = A>>(
        &mut self,
        world: &mut W,
        random: &mut LegacyRandom,
        positions: &mut BlockRandomPosition,
        budget: usize,
    ) -> Result<SpawningChunksProgress> {
        if self.phase == Phase::Failed {
            bail!("spawning chunk pass has already failed");
        }
        for _ in 0..budget {
            if self.phase == Phase::Finished {
                break;
            }
            if let Err(error) = self.step(world, random, positions) {
                self.phase = Phase::Failed;
                return Err(error);
            }
        }
        Ok(if self.phase == Phase::Finished {
            SpawningChunksProgress::Finished
        } else {
            SpawningChunksProgress::Pending
        })
    }

    fn step<W: SpawningChunksWorld<Attempt = A>>(
        &mut self,
        world: &mut W,
        random: &mut LegacyRandom,
        positions: &mut BlockRandomPosition,
    ) -> Result<()> {
        match self.phase {
            Phase::Shuffle => {
                PlayerSimulation::shuffle_spawning_chunks(self.chunks.as_mut(), random);
                self.phase = if self.chunks.as_ref().is_empty() {
                    Phase::Finished
                } else {
                    Phase::Chunk
                };
            }
            Phase::Chunk => {
                let chunk = self.chunks.as_ref()[self.next_chunk];
                world.enter_chunk(chunk)?;
                if world.in_entity_ticking_range(chunk)? {
                    world.tick_thunder(chunk, random, positions)?;
                }
                if self.category_count != 0 && world.can_spawn_entities_in_chunk(chunk)? {
                    self.attempt = Some(
                        world
                            .start_natural_spawn(chunk, &self.categories[..self.category_count])?,
                    );
                    self.phase = Phase::Attempt;
                } else {
                    self.next_chunk();
                }
            }
            Phase::Attempt => {
                let attempt = self.attempt.as_mut().expect("active spawn attempt");
                if world.advance_natural_spawn(attempt, random)? {
                    self.attempt = None;
                    self.next_chunk();
                }
            }
            Phase::Finished => {}
            Phase::Failed => bail!("spawning chunk pass has already failed"),
        }
        Ok(())
    }

    fn next_chunk(&mut self) {
        self.next_chunk += 1;
        self.phase = if self.next_chunk == self.chunks.as_ref().len() {
            Phase::Finished
        } else {
            Phase::Chunk
        };
    }
}
