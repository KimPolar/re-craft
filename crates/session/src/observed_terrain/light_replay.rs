//! Connect ordered session terrain events to a continuously observed engine.

use std::{
    collections::BTreeSet,
    sync::{Arc, Weak},
};

use anyhow::{Context, Result, ensure};
use native_world::{
    generation_light::{LightChannel, VisibleLightSnapshot},
    loaded::{BlockState, Chunk, ChunkPos, LIGHT_BYTES, World},
};

use super::{
    PublishedLightChunk, TerrainChange, TerrainEventBatch, TerrainObservation, TerrainReplayCursor,
};
use crate::worldgen::{QueuedGenerationLightEngine, SavedLightLoadOrder};

fn insert_saved_arrival(
    world: &mut World,
    position: ChunkPos,
    chunk: &Arc<Chunk>,
    saved_source: &Option<([u8; 32], Option<Arc<[i8]>>)>,
) -> Result<()> {
    ensure!(
        chunk.position == position && !world.chunks.contains_key(&position),
        "saved light chunk arrival differs"
    );
    world.chunks.insert(position, Arc::clone(chunk));
    world.missing_chunks.remove(&position);
    if let Some((fingerprint, order)) = saved_source {
        world.remember_saved_chunk_source(position, *fingerprint);
        if let Some(order) = order {
            ensure!(
                world.remember_saved_section_order(position, Arc::clone(order)),
                "saved light section order differs"
            );
        }
    } else {
        world.forget_saved_chunk_source(position);
    }
    Ok(())
}

/// One explicitly observed engine operation. Block drains and saved batches
/// consume the indicated number of consecutive terrain events; other steps
/// consume one event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionLightStep {
    LoadSaved {
        order: SavedLightLoadOrder,
    },
    /// Consecutive arrivals whose saved tasks and initialization callbacks
    /// were observed in one isolated engine batch, in arrival order.
    /// The caller must also have observed the subsequent callback drain.
    LoadSavedBatch {
        chunks: usize,
    },
    Unload,
    BlockDrain {
        edits: usize,
    },
    /// Adopt stored light only after it matches the observed engine output.
    LightPublished,
}

/// A detached light engine and terrain revision following one session journal.
/// Callers must supply the actual light-engine operations and drain boundaries;
/// terrain events by themselves do not establish Java's asynchronous ordering.
#[derive(Clone)]
pub struct SessionLightReplay {
    identity: Weak<()>,
    sequence: u64,
    world: Arc<World>,
    engine: Arc<QueuedGenerationLightEngine>,
    pending_block: BTreeSet<(ChunkPos, i8)>,
    pending_sky: BTreeSet<(ChunkPos, i8)>,
}

/// Identifies the session event revision used by a detached generation job.
#[derive(Clone)]
pub struct SessionLightReplayStamp {
    pub(super) identity: Weak<()>,
    pub(super) sequence: u64,
    pub(crate) has_skylight: bool,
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
            engine: Arc::new(engine),
            pending_block: BTreeSet::new(),
            pending_sky: BTreeSet::new(),
        })
    }

    pub fn belongs_to(&self, observation: &TerrainObservation) -> bool {
        Weak::ptr_eq(&self.identity, &Arc::downgrade(&observation.identity))
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn engine(&self) -> &QueuedGenerationLightEngine {
        self.engine.as_ref()
    }

    /// Share this immutable revision with a worker without copying the light
    /// engine on the simulation thread. A stamp must still be revalidated
    /// against the session before a worker result can be used.
    pub fn engine_snapshot(&self) -> Arc<QueuedGenerationLightEngine> {
        Arc::clone(&self.engine)
    }

    pub fn world(&self) -> &Arc<World> {
        &self.world
    }

    pub(crate) fn verify_stored_light(&self) -> Result<()> {
        ensure!(
            self.pending_block.is_empty() && self.pending_sky.is_empty(),
            "session light publication has not caught up with the replay"
        );
        Ok(())
    }

    /// Capture a replay revision for later session revalidation. The session
    /// must separately confirm there are no unread or newly recorded events.
    pub fn stamp(&self, observation: &TerrainObservation) -> Result<SessionLightReplayStamp> {
        ensure!(
            self.belongs_to(observation) && self.sequence == observation.cursor,
            "terrain light replay has not reached the observation cursor"
        );
        self.verify_stored_light()?;
        Ok(SessionLightReplayStamp {
            identity: Weak::clone(&self.identity),
            sequence: self.sequence,
            has_skylight: self.engine.tracker().snapshot().has_sky_channel(),
        })
    }

    /// Apply every event in one batch transactionally. Unsupported generated
    /// transfers require their own observed light history and are rejected.
    pub fn apply_batch(
        &mut self,
        observation: &TerrainObservation,
        batch: &TerrainEventBatch,
        steps: &[SessionLightStep],
        is_air: impl FnMut(&BlockState) -> Option<bool>,
    ) -> Result<()> {
        self.apply_batch_at(
            &observation.replay_cursor(),
            batch,
            steps,
            is_air,
            || Ok(()),
        )
    }

    pub(super) fn validate_batch_at(
        &self,
        cursor: &TerrainReplayCursor,
        batch: &TerrainEventBatch,
    ) -> Result<std::ops::Range<u64>> {
        ensure!(
            cursor.identity.strong_count() > 0
                && Weak::ptr_eq(&self.identity, &cursor.identity)
                && Weak::ptr_eq(&batch.identity, &cursor.identity),
            "terrain light replay belongs to another observation"
        );
        let range = batch.sequence();
        ensure!(
            range.start == self.sequence && range.end <= cursor.sequence,
            "terrain light event batches are missing or out of order"
        );
        ensure!(
            range.end.checked_sub(range.start) == u64::try_from(batch.events().len()).ok(),
            "terrain light event sequence is invalid"
        );
        Ok(range)
    }

    /// The cursor freezes the delivered revision while the session continues
    /// observing later events. No result may be used without revalidation.
    pub(super) fn apply_batch_at(
        &mut self,
        cursor: &TerrainReplayCursor,
        batch: &TerrainEventBatch,
        steps: &[SessionLightStep],
        mut is_air: impl FnMut(&BlockState) -> Option<bool>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        check()?;
        let range = self.validate_batch_at(cursor, batch)?;
        let mut offset = 0;
        for step in steps {
            check()?;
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
                SessionLightStep::LoadSavedBatch { chunks } => {
                    ensure!(
                        chunks != 0,
                        "an empty saved light batch has no terrain events"
                    );
                    let end = offset
                        .checked_add(chunks)
                        .context("light event range overflow")?;
                    let events = batch
                        .events()
                        .get(offset..end)
                        .context("light event range is invalid")?;
                    ensure!(
                        events
                            .iter()
                            .all(|event| matches!(event.change, TerrainChange::Loaded { .. })),
                        "saved light batch includes a non-load event"
                    );
                    offset = end;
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
                SessionLightStep::LightPublished => {
                    ensure!(
                        matches!(
                            batch.events().get(offset).map(|event| &event.change),
                            Some(TerrainChange::LightPublished { .. })
                        ),
                        "expected published light storage"
                    );
                    offset += 1;
                }
            }
        }
        ensure!(
            offset == batch.events().len(),
            "terrain light events were omitted"
        );
        if batch.events().is_empty() {
            check()?;
            self.sequence = range.end;
            return Ok(());
        }

        let mut world = Arc::clone(&self.world);
        ensure!(
            Arc::make_mut(&mut world).adopt_registries_snapshot(batch.registries()),
            "terrain light registries differ"
        );
        let mut engine = self.engine.as_ref().clone();
        let mut pending_block = self.pending_block.clone();
        let mut pending_sky = self.pending_sky.clone();
        let mut offset = 0;
        for step in steps {
            check()?;
            match *step {
                SessionLightStep::LoadSaved { order } => {
                    let TerrainChange::Loaded {
                        position,
                        chunk,
                        saved_source,
                    } = &batch.events()[offset].change
                    else {
                        unreachable!("event type was checked")
                    };
                    let current = Arc::make_mut(&mut world);
                    insert_saved_arrival(current, *position, chunk, saved_source)?;
                    engine.load_saved_world_chunk(&world, *position, order, &mut is_air)?;
                    offset += 1;
                }
                SessionLightStep::LoadSavedBatch { chunks } => {
                    let end = offset + chunks;
                    let mut positions = Vec::with_capacity(chunks);
                    for event in &batch.events()[offset..end] {
                        let TerrainChange::Loaded {
                            position,
                            chunk,
                            saved_source,
                        } = &event.change
                        else {
                            unreachable!("event type was checked")
                        };
                        let current = Arc::make_mut(&mut world);
                        insert_saved_arrival(current, *position, chunk, saved_source)?;
                        positions.push(*position);
                    }
                    engine.load_saved_world_batch(&world, &positions, &mut is_air)?;
                    offset = end;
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
                    let affected = affected_light_columns(&changes)?;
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
                    let snapshot = engine.tracker().snapshot();
                    let mut previous = VisibleLightSnapshot::new(
                        snapshot.has_block_channel(),
                        snapshot.has_sky_channel(),
                    );
                    for &position in &affected {
                        if let Some(column) = snapshot.complete_column(position) {
                            previous.insert_complete_column(position, column);
                        }
                    }
                    engine.apply_observed_world_edits(&world, &changes, &mut is_air)?;
                    record_changed_stored_layers(
                        &previous,
                        engine.tracker().snapshot(),
                        &world,
                        &affected,
                        &mut pending_block,
                        &mut pending_sky,
                    );
                    offset = end;
                }
                SessionLightStep::LightPublished => {
                    let TerrainChange::LightPublished { channel, chunks } =
                        &batch.events()[offset].change
                    else {
                        unreachable!("event type was checked")
                    };
                    let before = Arc::clone(&world);
                    let mut seen = std::collections::BTreeSet::new();
                    for PublishedLightChunk {
                        position,
                        before: source,
                        after,
                    } in chunks
                    {
                        ensure!(seen.insert(*position), "duplicate published light chunk");
                        let current = world
                            .chunks
                            .get(position)
                            .context("published light chunk is missing")?;
                        ensure!(
                            same_chunk(current, source),
                            "published light source differs at {position:?}"
                        );
                        Arc::make_mut(&mut world)
                            .chunks
                            .insert(*position, Arc::clone(after));
                    }
                    engine.adopt_observed_light_storage(&before, &world, *channel, &seen)?;
                    offset += 1;
                }
            }
            reconcile_stored_layers(
                engine.tracker().snapshot(),
                &world,
                &mut pending_block,
                &mut pending_sky,
            );
        }
        check()?;
        self.world = world;
        self.engine = Arc::new(engine);
        self.sequence = range.end;
        self.pending_block = pending_block;
        self.pending_sky = pending_sky;
        Ok(())
    }
}

fn same_chunk(a: &native_world::loaded::Chunk, b: &native_world::loaded::Chunk) -> bool {
    if a.position != b.position
        || a.status != b.status
        || a.block_light_correct != b.block_light_correct
        || a.sections.len() != b.sections.len()
    {
        return false;
    }
    a.sections.iter().all(|(y, left)| {
        b.sections.get(y).is_some_and(|right| {
            Arc::ptr_eq(left, right)
                || (left.blocks == right.blocks
                    && left.biomes == right.biomes
                    && left.block_light == right.block_light
                    && left.sky_light == right.sky_light)
        })
    })
}

#[derive(Clone, Copy)]
enum LightValues<'a> {
    Bytes(&'a [u8; LIGHT_BYTES]),
    Repeated(&'a [u8]),
    Filled(u8),
}

impl LightValues<'_> {
    fn matches(self, other: Self) -> bool {
        match (self, other) {
            (Self::Bytes(a), Self::Bytes(b)) => std::ptr::eq(a, b) || a == b,
            (Self::Repeated(a), Self::Repeated(b)) => a == b,
            (Self::Filled(a), Self::Filled(b)) => a == b,
            (Self::Bytes(bytes), Self::Repeated(slice))
            | (Self::Repeated(slice), Self::Bytes(bytes)) => {
                bytes.chunks_exact(slice.len()).all(|part| part == slice)
            }
            (Self::Bytes(bytes), Self::Filled(value))
            | (Self::Filled(value), Self::Bytes(bytes)) => bytes.iter().all(|&v| v == value),
            (Self::Repeated(bytes), Self::Filled(value))
            | (Self::Filled(value), Self::Repeated(bytes)) => bytes.iter().all(|&v| v == value),
        }
    }
}

fn visible_values(
    snapshot: &VisibleLightSnapshot,
    position: ChunkPos,
    y: i8,
    channel: LightChannel,
) -> Option<LightValues<'_>> {
    let column = snapshot.column(position)?;
    let y = i32::from(y);
    match channel {
        LightChannel::Block if snapshot.has_block_channel() => Some(
            column
                .block_layers()
                .get(&y)
                .map_or(LightValues::Filled(0), |layer| LightValues::Bytes(layer)),
        ),
        LightChannel::Sky if snapshot.has_sky_channel() => {
            if let Some(layer) = column.sky_layers().get(&y) {
                Some(LightValues::Bytes(layer))
            } else if let Some((_, above)) = column.sky_layers().range(y..).next() {
                Some(LightValues::Repeated(&above[..LIGHT_BYTES / 16]))
            } else {
                Some(LightValues::Filled(0xff))
            }
        }
        _ => None,
    }
}

fn record_changed_stored_layers(
    before: &VisibleLightSnapshot,
    after: &VisibleLightSnapshot,
    world: &World,
    affected: &BTreeSet<ChunkPos>,
    pending_block: &mut BTreeSet<(ChunkPos, i8)>,
    pending_sky: &mut BTreeSet<(ChunkPos, i8)>,
) {
    for &position in affected {
        let Some(chunk) = world.chunks.get(&position) else {
            continue;
        };
        for (&y, section) in &chunk.sections {
            for (channel, pending, represented) in [
                (
                    LightChannel::Block,
                    &mut *pending_block,
                    section.block_light.is_some() || chunk.block_light_correct,
                ),
                (
                    LightChannel::Sky,
                    &mut *pending_sky,
                    section.sky_light.is_some(),
                ),
            ] {
                if !represented {
                    continue;
                }
                let old = visible_values(before, position, y, channel);
                let new = visible_values(after, position, y, channel);
                let changed = match (old, new) {
                    (Some(old), Some(new)) => !old.matches(new),
                    (None, None) => false,
                    _ => true,
                };
                if changed {
                    pending.insert((position, y));
                }
            }
        }
    }
}

/// Both queued light checks and section-status changes cover at most a
/// two-chunk horizontal halo around each observed block edit.
fn affected_light_columns(
    edits: &[crate::worldgen::ObservedLightEdit],
) -> Result<BTreeSet<ChunkPos>> {
    let mut affected = BTreeSet::new();
    for edit in edits {
        let center = ChunkPos {
            x: edit.position[0].div_euclid(16),
            z: edit.position[2].div_euclid(16),
        };
        for dx in -2..=2 {
            for dz in -2..=2 {
                affected.insert(ChunkPos {
                    x: center.x.checked_add(dx).context("light X overflow")?,
                    z: center.z.checked_add(dz).context("light Z overflow")?,
                });
            }
        }
    }
    Ok(affected)
}

fn reconcile_stored_layers(
    snapshot: &VisibleLightSnapshot,
    world: &World,
    pending_block: &mut BTreeSet<(ChunkPos, i8)>,
    pending_sky: &mut BTreeSet<(ChunkPos, i8)>,
) {
    for (channel, pending) in [
        (LightChannel::Block, pending_block),
        (LightChannel::Sky, pending_sky),
    ] {
        pending.retain(|&(position, y)| {
            let Some(chunk) = world.chunks.get(&position) else {
                return false;
            };
            let Some(section) = chunk.sections.get(&y) else {
                return false;
            };
            let actual = match channel {
                LightChannel::Block => section
                    .block_light
                    .as_deref()
                    .map(LightValues::Bytes)
                    .or_else(|| chunk.block_light_correct.then_some(LightValues::Filled(0))),
                LightChannel::Sky => section.sky_light.as_deref().map(LightValues::Bytes),
            };
            let Some(actual) = actual else {
                return channel == LightChannel::Block;
            };
            !visible_values(snapshot, position, y, channel)
                .is_some_and(|visible| visible.matches(actual))
        });
    }
}
