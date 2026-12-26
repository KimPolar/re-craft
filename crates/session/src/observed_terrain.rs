//! Ordered terrain changes observed while a loaded session is running.
//!
//! This records block writes, logical chunk membership, and published light
//! storage. It does not establish Java light-engine drain boundaries, block
//! entities, scheduled ticks, or sidecars; those require separate evidence.

use std::sync::{Arc, Weak};

use anyhow::{Context, Result, ensure};
use native_world::{
    generation_light::LightChannel,
    loaded::{BlockStateId, Chunk, ChunkPos, World, WorldRegistriesSnapshot},
};

mod light_replay;
mod light_worker;
pub use light_replay::{SessionLightReplay, SessionLightReplayStamp, SessionLightStep};
pub use light_worker::{
    SessionLightReplayResult, SessionLightReplayStartError, SessionLightReplayWorker,
};

// Loaded chunks are pinned until the consumer takes the next batch. Keep both
// the number of writes and the number of retained chunk payloads bounded.
const MAX_EVENTS: usize = 8_192;
const MAX_LOADED_CHUNKS: usize = 64;

#[derive(Clone, Debug)]
pub struct InstalledTerrainChunk {
    pub position: ChunkPos,
    pub before: Option<Arc<Chunk>>,
    pub after: Arc<Chunk>,
}

/// Stored arrays before and after one completed session lighting operation.
#[derive(Clone, Debug)]
pub struct PublishedLightChunk {
    pub position: ChunkPos,
    pub before: Arc<Chunk>,
    pub after: Arc<Chunk>,
}

#[derive(Clone, Debug)]
pub enum TerrainChange {
    Block {
        position: [i32; 3],
        /// None means the original section did not contain block data.
        before: Option<BlockStateId>,
        after: BlockStateId,
    },
    Loaded {
        position: ChunkPos,
        chunk: Arc<Chunk>,
        /// Fingerprint and, when available, section order from the saved source.
        saved_source: Option<([u8; 32], Option<Arc<[i8]>>)>,
    },
    Unloaded {
        position: ChunkPos,
    },
    /// A generated transfer replaces these chunks in one atomic operation.
    /// The event does not contain the generation light-engine history.
    Installed {
        chunks: Vec<InstalledTerrainChunk>,
    },
    /// A completed block or sky update, including an empty successful drain.
    LightPublished {
        channel: LightChannel,
        chunks: Vec<PublishedLightChunk>,
    },
    /// A dimension capability change needs a new observed light engine.
    LightConfiguration {
        has_skylight: bool,
    },
}

#[derive(Clone, Debug)]
pub struct TerrainEvent {
    pub tick: u64,
    pub change: TerrainChange,
}

/// A single consumer's starting point and ordered cursor for a session.
pub struct TerrainObservation {
    identity: Arc<()>,
    initial_world: Weak<World>,
    initial_tick: u64,
    cursor: u64,
}

/// A detached upper bound for batches already delivered to an observation.
/// The owning observation remains on the session thread.
pub(super) struct TerrainReplayCursor {
    identity: Weak<()>,
    sequence: u64,
}

impl TerrainObservation {
    pub fn initial_tick(&self) -> u64 {
        self.initial_tick
    }

    fn replay_cursor(&self) -> TerrainReplayCursor {
        TerrainReplayCursor {
            identity: Arc::downgrade(&self.identity),
            sequence: self.cursor,
        }
    }
}

/// Events between two successive reads. Chunk and block IDs refer to the
/// append-only state and biome registries, including newly loaded IDs.
#[cfg_attr(test, derive(Clone))]
pub struct TerrainEventBatch {
    identity: Weak<()>,
    start: u64,
    end: u64,
    registries: WorldRegistriesSnapshot,
    events: Vec<TerrainEvent>,
}

impl TerrainEventBatch {
    #[cfg(test)]
    pub(crate) fn omit_saved_section_order_for_test(&mut self, position: ChunkPos) -> bool {
        for event in &mut self.events {
            if let TerrainChange::Loaded {
                position: loaded,
                saved_source: Some((_, order)),
                ..
            } = &mut event.change
                && *loaded == position
            {
                return order.take().is_some();
            }
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn omit_light_chunk_for_test(&mut self, position: ChunkPos) -> bool {
        for event in &mut self.events {
            if let TerrainChange::LightPublished { chunks, .. } = &mut event.change
                && let Some(index) = chunks.iter().position(|chunk| chunk.position == position)
            {
                chunks.remove(index);
                return true;
            }
        }
        false
    }

    pub fn belongs_to(&self, observation: &TerrainObservation) -> bool {
        Weak::ptr_eq(&self.identity, &Arc::downgrade(&observation.identity))
    }

    pub fn sequence(&self) -> std::ops::Range<u64> {
        self.start..self.end
    }

    pub fn registries(&self) -> &WorldRegistriesSnapshot {
        &self.registries
    }

    pub fn events(&self) -> &[TerrainEvent] {
        &self.events
    }

    /// Resolve a contiguous range of block writes for the queued light engine.
    /// The caller must separately establish the engine's drain boundaries and
    /// process all intervening chunk and generated-install events in order.
    pub fn light_edits(
        &self,
        range: std::ops::Range<usize>,
    ) -> Result<Vec<crate::worldgen::ObservedLightEdit>> {
        let events = self
            .events
            .get(range)
            .context("terrain event range is invalid")?;
        events
            .iter()
            .map(|event| {
                let TerrainChange::Block {
                    position,
                    before: Some(before),
                    after,
                } = &event.change
                else {
                    anyhow::bail!("terrain event is not a complete block change");
                };
                Ok(crate::worldgen::ObservedLightEdit {
                    position: *position,
                    before: self
                        .registries
                        .state(*before)
                        .context("previous terrain block state is missing")?
                        .clone(),
                    after: self
                        .registries
                        .state(*after)
                        .context("replacement terrain block state is missing")?
                        .clone(),
                })
            })
            .collect()
    }
}

pub(crate) struct TerrainJournal {
    identity: Weak<()>,
    delivered: u64,
    next: u64,
    events: Vec<TerrainEvent>,
    loaded_chunks: usize,
    incomplete: bool,
    registries: WorldRegistriesSnapshot,
}

impl TerrainJournal {
    pub(crate) fn new(
        tick: u64,
        registries: WorldRegistriesSnapshot,
        world: &Arc<World>,
    ) -> (Self, TerrainObservation) {
        let identity = Arc::new(());
        (
            Self {
                identity: Arc::downgrade(&identity),
                delivered: 0,
                next: 0,
                events: Vec::new(),
                loaded_chunks: 0,
                incomplete: false,
                registries,
            },
            TerrainObservation {
                identity,
                initial_world: Arc::downgrade(world),
                initial_tick: tick,
                cursor: 0,
            },
        )
    }

    pub(crate) fn record(&mut self, tick: u64, change: TerrainChange) {
        if self.is_abandoned() {
            self.invalidate();
            return;
        }
        if self.incomplete {
            return;
        }
        let retained = match &change {
            TerrainChange::Loaded { .. } => 1,
            TerrainChange::Installed { chunks } => chunks
                .iter()
                .map(|chunk| 1 + usize::from(chunk.before.is_some()))
                .sum(),
            TerrainChange::LightPublished { chunks, .. } => chunks.len().saturating_mul(2),
            _ => 0,
        };
        let Some(next) = self.next.checked_add(1) else {
            self.invalidate();
            return;
        };
        let Some(loaded_chunks) = self.loaded_chunks.checked_add(retained) else {
            self.invalidate();
            return;
        };
        if self.events.len() == MAX_EVENTS || loaded_chunks > MAX_LOADED_CHUNKS {
            self.invalidate();
            return;
        }
        self.events.push(TerrainEvent { tick, change });
        self.loaded_chunks = loaded_chunks;
        self.next = next;
    }

    fn invalidate(&mut self) {
        self.events.clear();
        self.loaded_chunks = 0;
        self.incomplete = true;
    }

    pub(crate) fn matches(&self, observation: &TerrainObservation) -> bool {
        Weak::ptr_eq(&self.identity, &Arc::downgrade(&observation.identity))
    }

    pub(crate) fn is_abandoned(&self) -> bool {
        self.identity.strong_count() == 0
    }

    pub(crate) fn is_caught_up(&self, observation: &TerrainObservation, replayed: u64) -> bool {
        self.matches(observation)
            && !self.incomplete
            && observation.cursor == self.delivered
            && self.delivered == self.next
            && replayed == self.next
    }

    pub(crate) fn matches_light_stamp(&self, stamp: &SessionLightReplayStamp) -> bool {
        !self.incomplete
            && !self.is_abandoned()
            && Weak::ptr_eq(&self.identity, &stamp.identity)
            && self.delivered == self.next
            && stamp.sequence == self.next
    }

    pub(crate) fn take(
        &mut self,
        observation: &mut TerrainObservation,
        registries: WorldRegistriesSnapshot,
    ) -> Result<TerrainEventBatch> {
        ensure!(
            self.matches(observation),
            "terrain observation belongs to another session"
        );
        ensure!(
            !self.incomplete,
            "terrain observation overflowed; restart it"
        );
        ensure!(
            observation.cursor == self.delivered,
            "terrain observation cursor is stale"
        );
        if !registries.extends(&self.registries) {
            self.invalidate();
            anyhow::bail!("terrain observation registries changed; restart it");
        }
        let start = self.delivered;
        let end = self.next;
        let events = std::mem::take(&mut self.events);
        self.loaded_chunks = 0;
        self.delivered = end;
        observation.cursor = end;
        self.registries = registries.clone();
        Ok(TerrainEventBatch {
            identity: Weak::clone(&self.identity),
            start,
            end,
            registries,
            events,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn overflow_never_returns_a_partial_history() {
        let world = Arc::new(World::new("minecraft:overworld"));
        let (mut journal, mut observation) =
            TerrainJournal::new(4, world.registries_snapshot(), &world);
        for position in 0..=MAX_EVENTS {
            journal.record(
                4,
                TerrainChange::Block {
                    position: [position as i32, 0, 0],
                    before: Some(BlockStateId(0)),
                    after: BlockStateId(1),
                },
            );
        }
        assert!(journal.events.is_empty());
        assert!(
            journal
                .take(&mut observation, world.registries_snapshot())
                .is_err()
        );
        journal.record(
            5,
            TerrainChange::Unloaded {
                position: ChunkPos { x: 0, z: 0 },
            },
        );
        assert!(
            journal
                .take(&mut observation, world.registries_snapshot())
                .is_err()
        );
    }

    #[test]
    fn retained_chunk_limit_releases_payloads_and_registry_mismatch_stays_invalid() {
        let mut world = World::new("minecraft:overworld");
        world.intern_state(native_world::loaded::BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let world = Arc::new(world);
        let (mut journal, mut observation) =
            TerrainJournal::new(0, world.registries_snapshot(), &world);
        let position = ChunkPos { x: 0, z: 0 };
        let chunk = Arc::new(Chunk {
            position,
            status: Some("minecraft:full".into()),
            block_light_correct: true,
            sections: BTreeMap::new(),
        });
        let weak = Arc::downgrade(&chunk);
        for _ in 0..=MAX_LOADED_CHUNKS {
            journal.record(
                0,
                TerrainChange::Loaded {
                    position,
                    chunk: Arc::clone(&chunk),
                    saved_source: None,
                },
            );
        }
        drop(chunk);
        assert!(weak.upgrade().is_none());
        assert!(
            journal
                .take(&mut observation, world.registries_snapshot())
                .is_err()
        );

        let (mut journal, mut observation) =
            TerrainJournal::new(0, world.registries_snapshot(), &world);
        let other = World::new("minecraft:overworld");
        assert!(
            journal
                .take(&mut observation, other.registries_snapshot())
                .is_err()
        );
        assert!(
            journal
                .take(&mut observation, world.registries_snapshot())
                .is_err()
        );
    }
}
