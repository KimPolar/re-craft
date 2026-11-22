//! Connect ordered session terrain events to a continuously observed engine.

use std::sync::{Arc, Weak};

use anyhow::{Context, Result, ensure};
use native_world::loaded::{BlockState, World};

use super::{TerrainChange, TerrainEventBatch, TerrainObservation};
use crate::worldgen::{QueuedGenerationLightEngine, SavedLightLoadOrder};

/// One explicitly observed engine operation. Each operation consumes the next
/// terrain event, except a block drain which consumes `edits` consecutive writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionLightStep {
    LoadSaved { order: SavedLightLoadOrder },
    Unload,
    BlockDrain { edits: usize },
}

/// A detached light engine and terrain revision following one session journal.
/// Callers must supply the actual light-engine operations and drain boundaries;
/// terrain events by themselves do not establish Java's asynchronous ordering.
pub struct SessionLightReplay {
    identity: Weak<()>,
    sequence: u64,
    world: Arc<World>,
    engine: QueuedGenerationLightEngine,
}

/// Identifies the session event revision used by a detached generation job.
#[derive(Clone)]
pub struct SessionLightReplayStamp {
    pub(super) identity: Weak<()>,
    pub(super) sequence: u64,
}

impl SessionLightReplay {
    /// Start at the exact snapshot returned when observation began. The caller
    /// remains responsible for the engine's complete preceding light history.
    pub fn new(
        observation: &TerrainObservation,
        initial_world: Arc<World>,
        engine: QueuedGenerationLightEngine,
    ) -> Result<Self> {
        ensure!(
            observation.cursor == 0,
            "terrain observation has already advanced"
        );
        ensure!(
            Weak::ptr_eq(&observation.initial_world, &Arc::downgrade(&initial_world)),
            "initial terrain belongs to another observation"
        );
        engine.verify_world(&initial_world)?;
        Ok(Self {
            identity: Arc::downgrade(&observation.identity),
            sequence: 0,
            world: initial_world,
            engine,
        })
    }

    pub fn belongs_to(&self, observation: &TerrainObservation) -> bool {
        Weak::ptr_eq(&self.identity, &Arc::downgrade(&observation.identity))
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn engine(&self) -> &QueuedGenerationLightEngine {
        &self.engine
    }

    pub fn world(&self) -> &Arc<World> {
        &self.world
    }

    /// Capture a replay revision for later session revalidation. The session
    /// must separately confirm there are no unread or newly recorded events.
    pub fn stamp(&self, observation: &TerrainObservation) -> Result<SessionLightReplayStamp> {
        ensure!(
            self.belongs_to(observation) && self.sequence == observation.cursor,
            "terrain light replay has not reached the observation cursor"
        );
        Ok(SessionLightReplayStamp {
            identity: Weak::clone(&self.identity),
            sequence: self.sequence,
        })
    }

    /// Apply every event in one batch transactionally. Unsupported generated
    /// transfers require their own observed light history and are rejected.
    pub fn apply_batch(
        &mut self,
        observation: &TerrainObservation,
        batch: &TerrainEventBatch,
        steps: &[SessionLightStep],
        mut is_air: impl FnMut(&BlockState) -> Option<bool>,
    ) -> Result<()> {
        ensure!(
            self.belongs_to(observation) && batch.belongs_to(observation),
            "terrain light replay belongs to another observation"
        );
        let range = batch.sequence();
        ensure!(
            range.start == self.sequence && range.end <= observation.cursor,
            "terrain light event batches are missing or out of order"
        );
        ensure!(
            range.end.checked_sub(range.start) == u64::try_from(batch.events().len()).ok(),
            "terrain light event sequence is invalid"
        );
        let mut offset = 0;
        for step in steps {
            match *step {
                SessionLightStep::LoadSaved { .. } => {
                    ensure!(
                        matches!(
                            batch.events().get(offset).map(|event| &event.change),
                            Some(TerrainChange::Loaded { .. })
                        ),
                        "expected a saved chunk load"
                    );
                    offset += 1;
                }
                SessionLightStep::Unload => {
                    ensure!(
                        matches!(
                            batch.events().get(offset).map(|event| &event.change),
                            Some(TerrainChange::Unloaded { .. })
                        ),
                        "expected a chunk unload"
                    );
                    offset += 1;
                }
                SessionLightStep::BlockDrain { edits } => {
                    ensure!(edits != 0, "an empty block drain has no terrain events");
                    let end = offset
                        .checked_add(edits)
                        .context("light event range overflow")?;
                    let events = batch
                        .events()
                        .get(offset..end)
                        .context("light event range is invalid")?;
                    ensure!(
                        events.iter().all(|event| matches!(
                            event.change,
                            TerrainChange::Block {
                                before: Some(_),
                                ..
                            }
                        )),
                        "light drain includes an incomplete or non-block event"
                    );
                    offset = end;
                }
            }
        }
        ensure!(
            offset == batch.events().len(),
            "terrain light events were omitted"
        );
        if batch.events().is_empty() {
            self.sequence = range.end;
            return Ok(());
        }

        let mut world = Arc::clone(&self.world);
        ensure!(
            Arc::make_mut(&mut world).adopt_registries_snapshot(batch.registries()),
            "terrain light registries differ"
        );
        let mut engine = self.engine.clone();
        let mut offset = 0;
        for step in steps {
            match *step {
                SessionLightStep::LoadSaved { order } => {
                    let TerrainChange::Loaded { position, chunk } = &batch.events()[offset].change
                    else {
                        unreachable!("event type was checked")
                    };
                    let current = Arc::make_mut(&mut world);
                    ensure!(
                        chunk.position == *position && !current.chunks.contains_key(position),
                        "saved light chunk arrival differs"
                    );
                    current.chunks.insert(*position, Arc::clone(chunk));
                    current.missing_chunks.remove(position);
                    engine.load_saved_world_chunk(&world, *position, order, &mut is_air)?;
                    offset += 1;
                }
                SessionLightStep::Unload => {
                    let TerrainChange::Unloaded { position } = batch.events()[offset].change else {
                        unreachable!("event type was checked")
                    };
                    let before = Arc::clone(&world);
                    ensure!(
                        Arc::make_mut(&mut world).chunks.remove(&position).is_some(),
                        "unloaded light chunk is missing"
                    );
                    engine.unload_world_chunk(&before, &world, position)?;
                    offset += 1;
                }
                SessionLightStep::BlockDrain { edits } => {
                    let end = offset + edits;
                    let changes = batch.light_edits(offset..end)?;
                    for event in &batch.events()[offset..end] {
                        let TerrainChange::Block {
                            position: [x, y, z],
                            before: Some(before),
                            after,
                        } = event.change
                        else {
                            unreachable!("block edits were checked")
                        };
                        let current = Arc::make_mut(&mut world);
                        ensure!(
                            current.block_id(x, y, z) == Some(before),
                            "observed light block source differs"
                        );
                        ensure!(
                            current.set_block_id(x, y, z, after)?,
                            "observed light block did not change"
                        );
                    }
                    engine.apply_observed_world_edits(&world, &changes, &mut is_air)?;
                    offset = end;
                }
            }
        }
        self.world = world;
        self.engine = engine;
        self.sequence = range.end;
        Ok(())
    }
}
