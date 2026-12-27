//! Activate saved tick delays only after the corresponding preparation check.
//!
//! This does not establish the Java holder's ticking readiness or a complete
//! gameplay save. New schedules remain separate from original pending entries.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};

use super::{
    BlockSetCheck, CollectedBlockTick, CompletedSavedPostprocessing, FluidTickKey,
    GeneratedTickOrder, GenerationTerrainGuard, GenerationTerrainStage, LoadedSession,
    PendingSavedTickActivation, ScheduledFluid, generated_block_key, generated_fluid_key,
};
use crate::worldgen::chunk_ticks::{
    CapturedTickAttempt, ChunkTicks, ConvertedChunkTicks, IndexedRegionQueue, RegionTicks,
    ReplayedGeneratedTickHistory, ReplayedGeneratedTickStep, SavedTick, ScheduleOutcome,
    ScheduledTick, TickRegistry, TickScheduleCounter,
};
use native_world::loaded::{BlockState, ChunkPos, SavedBlockTick, SavedFluidTick};

#[path = "loaded_generated_tick_apply.rs"]
mod generated_tick_apply;
#[path = "loaded_generated_tick_sources.rs"]
mod generated_tick_sources;

type Order = (i128, i32, i64, u64);

struct NewTickSchedules {
    blocks: Vec<(Order, CollectedBlockTick)>,
    fluids: Vec<(Order, FluidTickKey)>,
    next_sub_tick: i64,
}

struct RebasedTickQueues {
    blocks: Arc<IndexedRegionQueue>,
    fluids: Arc<IndexedRegionQueue>,
    attempts: Vec<CapturedTickAttempt>,
    next_sub_tick: i64,
}

struct PostprocessingBlockEdit {
    relative: glam::IVec3,
    position: glam::IVec3,
    chunk: ChunkPos,
    section: i8,
    index: usize,
    expected: BlockState,
    replacement: BlockState,
}

struct PostprocessingBlockPlan {
    edits: Vec<PostprocessingBlockEdit>,
    heightmaps: BTreeMap<ChunkPos, Arc<native_persistence::heightmap::SpawnHeightmaps>>,
}

/// Immutable live LevelTicks indexes captured at one simulation boundary.
/// Holder readiness, terrain, lighting, entities, POIs and disk state require
/// their own checks before a postprocessing result can be published.
#[derive(Clone)]
pub struct SavedTickQueueCapture {
    session: Arc<()>,
    blocks: Arc<IndexedRegionQueue>,
    fluids: Arc<IndexedRegionQueue>,
    base_time: i64,
    game_time: i64,
    next_sub_tick: i64,
    tick: u64,
    packs: Option<native_persistence::world::WorldDataPackSnapshot>,
}

/// Generated scheduling replayed into one exact live queue snapshot. Terrain,
/// entities, holder callback order and disk data still require reconciliation.
pub struct ReplayedGeneratedTicks {
    capture: SavedTickQueueCapture,
    ticks: RegionTicks,
    history: Arc<ReplayedGeneratedTickHistory>,
    identity: Arc<()>,
}

/// Before and after one generated tick-container transition. Both the saved
/// pending lists and already scheduled heap entries retain their original
/// order and duplicate entries.
pub struct GeneratedTickContainerTransfer {
    position: ChunkPos,
    before: Option<ConvertedChunkTicks>,
    after: ConvertedChunkTicks,
    before_typed: Option<TypedGeneratedTickContainer>,
    after_typed: TypedGeneratedTickContainer,
}

struct TypedGeneratedTickEntries<K> {
    // Keys use the same order as the corresponding container entries. The
    // source tick data stays in the container rather than being copied again.
    pending: Option<Vec<K>>,
    queued: Vec<K>,
}

struct TypedGeneratedTickContainer {
    blocks: TypedGeneratedTickEntries<CollectedBlockTick>,
    fluids: TypedGeneratedTickEntries<FluidTickKey>,
}

/// A worker-prepared tick transfer bound to one replay and live capture. The
/// result retains exact queue indexes and typed tick entries, but cannot by
/// itself attach chunks, authorize a save, or establish holder callback order.
pub struct PreparedGeneratedTickTransfer {
    capture: SavedTickQueueCapture,
    replay: Arc<()>,
    blocks: Arc<IndexedRegionQueue>,
    fluids: Arc<IndexedRegionQueue>,
    history: Arc<ReplayedGeneratedTickHistory>,
    changes: Vec<GeneratedTickContainerTransfer>,
    next_sub_tick: i64,
}

impl GeneratedTickContainerTransfer {
    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn before(&self) -> Option<&ConvertedChunkTicks> {
        self.before.as_ref()
    }

    pub fn after(&self) -> &ConvertedChunkTicks {
        &self.after
    }
}

impl PreparedGeneratedTickTransfer {
    pub fn changes(&self) -> &[GeneratedTickContainerTransfer] {
        &self.changes
    }

    pub fn next_sub_tick(&self) -> i64 {
        self.next_sub_tick
    }

    /// Check that a later capture still shares the exact queues installed by
    /// this transfer. This does not validate terrain, entities or storage.
    pub fn matches_installed_queues(&self, captured: &SavedTickQueueCapture) -> bool {
        Arc::ptr_eq(&self.capture.session, &captured.session)
            && self.capture.base_time == captured.base_time
            && self.capture.game_time == captured.game_time
            && self.capture.tick == captured.tick
            && self.next_sub_tick == captured.next_sub_tick
            && Arc::ptr_eq(&self.blocks, &captured.blocks)
            && Arc::ptr_eq(&self.fluids, &captured.fluids)
    }

    pub fn is_current(&self, replay: &ReplayedGeneratedTicks, session: &LoadedSession) -> bool {
        Arc::ptr_eq(&self.replay, &replay.identity)
            && Arc::ptr_eq(&self.history, &replay.history)
            && session.verify_saved_tick_queues(&self.capture).is_ok()
    }

    /// Compare the changed source containers with the session's actual typed
    /// queues and uniqueness sets. This scans the queues once, so run it on a
    /// worker holding the session at a tick boundary. The caller must keep
    /// exclusive ownership until applying any later combined terrain, entity,
    /// holder and tick transaction; this check alone does not authorize one.
    pub fn verify_live_sources(
        &self,
        replay: &ReplayedGeneratedTicks,
        session: &LoadedSession,
    ) -> Result<()> {
        ensure!(
            self.is_current(replay, session),
            "generated tick transfer is stale"
        );
        session.verify_generated_tick_sources(self)
    }
}

impl ReplayedGeneratedTicks {
    pub fn ticks(&self) -> &RegionTicks {
        &self.ticks
    }

    pub fn is_current(&self, session: &LoadedSession) -> bool {
        session.verify_saved_tick_queues(&self.capture).is_ok()
    }

    /// Prepare only changed containers and the exact final indexes on a
    /// worker. Unsupported typed ticks reject the complete transfer without
    /// changing the live session or the replay.
    pub fn prepare_transfer(&self) -> Result<PreparedGeneratedTickTransfer> {
        self.prepare_transfer_for_targets(&[])
    }

    /// Also retain unchanged generated containers for the specified targets.
    /// A protochunk may become FULL without changing its tick queue, but its
    /// live typed queue still has to be verified before installing terrain.
    pub fn prepare_transfer_for_targets(
        &self,
        targets: &[ChunkPos],
    ) -> Result<PreparedGeneratedTickTransfer> {
        self.verify_history()?;
        let generated: BTreeSet<_> = self
            .history
            .steps
            .iter()
            .filter_map(|step| match step {
                ReplayedGeneratedTickStep::InitialRegistration { position, .. }
                | ReplayedGeneratedTickStep::Registration { position, .. } => Some(*position),
                _ => None,
            })
            .collect();
        let mut required = BTreeSet::new();
        for &position in targets {
            ensure!(required.insert(position), "duplicate generated tick target");
            ensure!(
                generated.contains(&position),
                "tick target was not registered by generation"
            );
        }
        ensure!(
            self.ticks.game_time() == self.capture.game_time,
            "replayed tick time differs from its live capture"
        );
        let blocks = Arc::new(
            self.ticks
                .captured_indexed_queue_for(TickRegistry::Block, &[])?,
        );
        let fluids = Arc::new(
            self.ticks
                .captured_indexed_queue_for(TickRegistry::Fluid, &[])?,
        );
        let registration = self.ticks.registration_order();
        ensure!(
            blocks.registration_order() == registration
                && fluids.registration_order() == registration,
            "replayed tick registrations differ"
        );
        let mut previous = self.capture.registration_order().iter();
        let mut expected = previous.next();
        for position in registration {
            if expected == Some(position) {
                expected = previous.next();
            }
        }
        ensure!(
            expected.is_none(),
            "replayed tick registrations lost their live order"
        );
        let mut changes = Vec::new();
        let mut missing = required.clone();
        for &position in registration {
            let before_blocks = self.capture.blocks.container(position);
            let before_fluids = self.capture.fluids.container(position);
            ensure!(
                before_blocks.is_some() == before_fluids.is_some(),
                "captured block and fluid containers differ at {position:?}"
            );
            let after = self
                .ticks
                .chunk(position)
                .context("replayed tick container missing")?;
            if before_blocks == Some(&after.blocks)
                && before_fluids == Some(&after.fluids)
                && !required.contains(&position)
            {
                continue;
            }
            let before =
                before_blocks
                    .zip(before_fluids)
                    .map(|(blocks, fluids)| ConvertedChunkTicks {
                        blocks: blocks.clone(),
                        fluids: fluids.clone(),
                    });
            let before_typed = before
                .as_ref()
                .map(|before| typed_generated_container(before, self.capture.game_time))
                .transpose()?;
            let after_typed = typed_generated_container(after, self.capture.game_time)?;
            changes.push(GeneratedTickContainerTransfer {
                position,
                before,
                after: after.clone(),
                before_typed,
                after_typed,
            });
            missing.remove(&position);
        }
        ensure!(missing.is_empty(), "generated tick target is missing");
        Ok(PreparedGeneratedTickTransfer {
            capture: self.capture.clone(),
            replay: Arc::clone(&self.identity),
            blocks,
            fluids,
            history: Arc::clone(&self.history),
            changes,
            next_sub_tick: self.ticks.next_sub_tick(),
        })
    }

    /// Check that the retained history accounts for every replayed scheduling
    /// attempt and activation in order. Run with the rest of transfer
    /// preparation on the worker, not on the simulation thread.
    fn verify_history(&self) -> Result<()> {
        let history = &self.history;
        ensure!(
            history.first_attempt == 0,
            "generated replay has earlier live attempts"
        );
        ensure!(
            self.ticks.live_attempts() == Some(history.attempts.as_slice()),
            "generated replay attempts changed"
        );
        let mut registered = BTreeMap::new();
        let mut registration_order = self.capture.registration_order().to_vec();
        for &position in self.capture.registration_order() {
            let blocks = self
                .capture
                .blocks
                .container(position)
                .context("captured block container missing")?;
            let fluids = self
                .capture
                .fluids
                .container(position)
                .context("captured fluid container missing")?;
            ensure!(
                registered
                    .insert(
                        position,
                        (
                            blocks.pending_saved().is_some(),
                            fluids.pending_saved().is_some()
                        )
                    )
                    .is_none(),
                "duplicate captured registration"
            );
        }
        let mut initial_seen = BTreeSet::new();
        let mut initial_finished = false;
        let mut next_attempt = history.first_attempt;
        let mut next_sub_tick = self.capture.next_sub_tick;
        for step in &history.steps {
            let registration = match step {
                ReplayedGeneratedTickStep::InitialRegistration {
                    position,
                    had_live_container,
                } => {
                    ensure!(
                        !initial_finished
                            && history.initial_order.get(initial_seen.len()) == Some(position),
                        "initial generated registration order changed"
                    );
                    ensure!(
                        initial_seen.insert(*position),
                        "duplicate initial generated registration"
                    );
                    let ticks = history
                        .initial
                        .get(position)
                        .context("initial generated container missing")?;
                    Some((*position, *had_live_container, ticks))
                }
                ReplayedGeneratedTickStep::Registration {
                    position,
                    ticks,
                    had_live_container,
                } => {
                    initial_finished = true;
                    Some((*position, *had_live_container, ticks.as_ref()))
                }
                ReplayedGeneratedTickStep::Schedule { attempt } => {
                    initial_finished = true;
                    ensure!(
                        *attempt == next_attempt,
                        "generated replay schedule order changed"
                    );
                    let entry = history
                        .attempts
                        .get(*attempt)
                        .context("generated replay schedule missing")?;
                    if entry.counter == TickScheduleCounter::Level {
                        ensure!(
                            entry.tick.sub_tick == next_sub_tick,
                            "generated replay sub-tick order changed"
                        );
                        next_sub_tick = next_sub_tick.wrapping_add(1);
                    }
                    let position = ChunkPos {
                        x: entry.tick.position[0].div_euclid(16),
                        z: entry.tick.position[2].div_euclid(16),
                    };
                    ensure!(
                        registered.contains_key(&position)
                            == (entry.outcome != ScheduleOutcome::MissingChunk),
                        "generated replay schedule registration changed"
                    );
                    next_attempt += 1;
                    None
                }
                ReplayedGeneratedTickStep::Unpack { position, pending } => {
                    initial_finished = true;
                    let status = registered
                        .get_mut(position)
                        .context("generated replay unpacked an unregistered container")?;
                    ensure!(
                        *status == (*pending, *pending),
                        "generated replay activation order changed"
                    );
                    *status = (false, false);
                    None
                }
            };
            if let Some((position, had_live_container, ticks)) = registration {
                ensure!(
                    ticks.blocks.pending_saved().is_some()
                        && ticks.fluids.pending_saved().is_some(),
                    "generated registration lacks pending ticks"
                );
                let previous = registered.insert(position, (true, true));
                if previous.is_none() {
                    registration_order.push(position);
                }
                ensure!(
                    previous.is_some() == had_live_container,
                    "generated registration history changed"
                );
                if let Some(previous) = previous {
                    ensure!(
                        previous == (true, true),
                        "generated replay replaced activated ticks"
                    );
                }
            }
        }
        ensure!(
            initial_seen.len() == history.initial.len()
                && initial_seen.len() == history.initial_order.len(),
            "initial generated registrations are incomplete"
        );
        ensure!(
            next_attempt == history.attempts.len() && next_sub_tick == self.ticks.next_sub_tick(),
            "generated replay schedule history is incomplete"
        );
        ensure!(
            registration_order.as_slice() == self.ticks.registration_order(),
            "generated replay registration order differs"
        );
        for (position, status) in registered {
            let ticks = self
                .ticks
                .chunk(position)
                .context("replayed container missing")?;
            ensure!(
                (
                    ticks.blocks.pending_saved().is_some(),
                    ticks.fluids.pending_saved().is_some()
                ) == status,
                "replayed activation history differs"
            );
        }
        Ok(())
    }
}

fn typed_generated_entries<K>(
    ticks: &ChunkTicks,
    time: i64,
    classify: impl Fn(&ScheduledTick) -> Option<K>,
) -> Result<TypedGeneratedTickEntries<K>> {
    let pending = ticks
        .pending_saved()
        .map(|pending| {
            pending
                .iter()
                .enumerate()
                .map(|(index, tick)| {
                    let trigger = time
                        .checked_add(i64::from(tick.delay))
                        .context("pending generated tick would overflow level time")?;
                    let scheduled = ScheduledTick {
                        kind: tick.kind.clone(),
                        position: tick.position,
                        trigger,
                        priority: tick.priority,
                        sub_tick: index as i64 - pending.len() as i64,
                    };
                    let key = classify(&scheduled).with_context(|| {
                        format!("unsupported pending generated tick {}", tick.kind)
                    })?;
                    Ok(key)
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    let queued = ticks
        .queued_ticks()
        .iter()
        .map(|tick| {
            let key = classify(tick)
                .with_context(|| format!("unsupported scheduled generated tick {}", tick.kind))?;
            Ok(key)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(TypedGeneratedTickEntries { pending, queued })
}

fn typed_generated_container(
    ticks: &ConvertedChunkTicks,
    time: i64,
) -> Result<TypedGeneratedTickContainer> {
    Ok(TypedGeneratedTickContainer {
        blocks: typed_generated_entries(&ticks.blocks, time, generated_block_key)?,
        fluids: typed_generated_entries(&ticks.fluids, time, generated_fluid_key)?,
    })
}

impl SavedTickQueueCapture {
    pub fn game_time(&self) -> i64 {
        self.game_time
    }

    pub fn next_sub_tick(&self) -> i64 {
        self.next_sub_tick
    }

    /// Actual attachment order of the registered tick containers.
    pub fn registration_order(&self) -> &[ChunkPos] {
        self.blocks.registration_order()
    }

    /// Replay a generated pass into these exact live queues on a worker.
    /// An already registered pristine container must be an unchanged prefix
    /// of the generated pending ticks. A conflicting container or changed
    /// scheduling outcome rejects the replay without changing either original.
    /// This is not authorization to attach chunks or write a world.
    pub fn replay_generated_ticks(
        &self,
        generated: &RegionTicks,
    ) -> Result<ReplayedGeneratedTicks> {
        let (ticks, history) = generated.replay_generated_on(self.isolated_region_ticks()?)?;
        Ok(ReplayedGeneratedTicks {
            capture: self.clone(),
            ticks,
            history,
            identity: Arc::new(()),
        })
    }

    pub(crate) fn belongs_to_terrain(&self, terrain: &GenerationTerrainStage) -> bool {
        Arc::ptr_eq(&self.session, &terrain.session)
    }

    pub(crate) fn data_packs(&self) -> Option<&native_persistence::world::WorldDataPackSnapshot> {
        self.packs.as_ref()
    }

    /// Deep-copy only on the worker thread, preserving the original index and
    /// heap layouts, pending entries, and the shared sub-tick counter.
    pub(crate) fn isolated_region_ticks(&self) -> Result<RegionTicks> {
        RegionTicks::from_indexed_queues(
            &self.blocks,
            &self.fluids,
            self.game_time,
            self.next_sub_tick,
        )
    }

    /// Compute the only queue change permitted by a no-effect callback. Run
    /// on the worker, since the captured index can cover many loaded chunks.
    pub(crate) fn expected_after_unpack(
        &self,
        center: ChunkPos,
    ) -> Result<(IndexedRegionQueue, IndexedRegionQueue)> {
        let mut blocks = self.blocks.as_ref().clone();
        let mut fluids = self.fluids.as_ref().clone();
        blocks.unpack_container(center, self.game_time)?;
        fluids.unpack_container(center, self.game_time)?;
        Ok((blocks, fluids))
    }

    /// Replay every schedule attempt before the holder unpacks its saved
    /// ticks. Duplicate and missing-container attempts still consume order.
    /// This is deliberately a worker-side check of both complete indexes.
    pub(crate) fn replay_postprocessing_schedules(
        &self,
        center: ChunkPos,
        attempts: &[CapturedTickAttempt],
        next_sub_tick: i64,
        final_blocks: &IndexedRegionQueue,
        final_fluids: &IndexedRegionQueue,
    ) -> Result<()> {
        let mut blocks = self.blocks.as_ref().clone();
        let mut fluids = self.fluids.as_ref().clone();
        let mut expected_sub_tick = self.next_sub_tick;
        for attempt in attempts {
            ensure!(
                attempt.counter == TickScheduleCounter::Level
                    && attempt.tick.sub_tick == expected_sub_tick,
                "postprocessing schedule order differs from its captured level"
            );
            expected_sub_tick = expected_sub_tick.wrapping_add(1);
            let queue = match attempt.registry {
                TickRegistry::Block => &mut blocks,
                TickRegistry::Fluid => &mut fluids,
            };
            ensure!(
                queue.schedule(attempt.tick.clone())? == attempt.outcome,
                "postprocessing schedule outcome differs from its captured level"
            );
        }
        ensure!(
            expected_sub_tick == next_sub_tick,
            "postprocessing sub-tick counter does not match its schedule attempts"
        );
        blocks.unpack_container(center, self.game_time)?;
        fluids.unpack_container(center, self.game_time)?;
        ensure!(
            &blocks == final_blocks && &fluids == final_fluids,
            "postprocessing schedules do not reproduce the captured indexes"
        );
        Ok(())
    }

    /// Replay a verified callback against the current queues. Requiring the
    /// same outcomes keeps the worker's control flow valid if queues changed.
    fn rebase_postprocessing_schedules(
        &self,
        original: &SavedTickQueueCapture,
        center: ChunkPos,
        attempts: &[CapturedTickAttempt],
        original_next_sub_tick: i64,
    ) -> Result<RebasedTickQueues> {
        let mut blocks = self.blocks.as_ref().clone();
        let mut fluids = self.fluids.as_ref().clone();
        let mut next = self.next_sub_tick;
        let mut old_next = original.next_sub_tick;
        let mut rebased = Vec::with_capacity(attempts.len());
        for attempt in attempts {
            ensure!(
                attempt.counter == TickScheduleCounter::Level && attempt.tick.sub_tick == old_next,
                "captured schedule order changed"
            );
            old_next = old_next.wrapping_add(1);
            let delay = i32::try_from(attempt.tick.trigger.wrapping_sub(original.game_time))
                .context("captured schedule delay is outside the Java integer range")?;
            let mut updated = attempt.clone();
            updated.tick.trigger = self.game_time.wrapping_add(i64::from(delay));
            updated.tick.sub_tick = next;
            next = next.wrapping_add(1);
            let queue = match updated.registry {
                TickRegistry::Block => &mut blocks,
                TickRegistry::Fluid => &mut fluids,
            };
            ensure!(
                queue.schedule(updated.tick.clone())? == updated.outcome,
                "postprocessing schedule outcome changed while preparing the callback"
            );
            rebased.push(updated);
        }
        ensure!(
            old_next == original_next_sub_tick,
            "captured schedule counter changed"
        );
        blocks.unpack_container(center, self.game_time)?;
        fluids.unpack_container(center, self.game_time)?;
        Ok(RebasedTickQueues {
            blocks: Arc::new(blocks),
            fluids: Arc::new(fluids),
            attempts: rebased,
            next_sub_tick: next,
        })
    }
}

impl LoadedSession {
    /// Sample the live fluid rules for a saved-chunk worker at this boundary.
    pub fn saved_ticking_rules(&self) -> (bool, crate::worldgen::GeneratedLavaRules) {
        (
            self.water_source_conversion,
            crate::worldgen::GeneratedLavaRules {
                fast_lava: self.fast_lava,
                source_conversion: self.lava_source_conversion,
            },
        )
    }

    /// Dispatch a holder callback without a worker when its saved chunk has
    /// no postprocessing work, or that work was already reconciled for this
    /// same source. `false` leaves the queued callback untouched for a worker.
    /// The caller must use the actual holder and preserve executor order.
    pub fn dispatch_simple_saved_ticking(
        &mut self,
        future: &mut crate::ticking_preparation::TickingPreparation,
    ) -> Result<bool> {
        use crate::ticking_preparation::{FullFutureResult, ticking_dependencies};

        ensure!(
            self.holder_managed_saved_ticks,
            "saved ticks are not holder-managed"
        );
        if !future.has_ready_callback() {
            return future.dispatch(
                |_| anyhow::bail!("unexpected ticking preparation"),
                |_| Ok(()),
                |_| Ok(()),
            );
        }
        ensure!(
            future.accepts_prepared_callback(),
            "saved ticking callback is not owned by a holder"
        );
        let center = future.center();
        let source = self
            .world
            .saved_chunk_source(center)
            .context("saved ticking source is missing")?;
        let completed = self.completed_saved_postprocessing.get(&center);
        if let Some(completed) = completed {
            ensure!(
                completed.source == source,
                "completed postprocessing source changed"
            );
        } else if self.check_saved_chunk_preparation(center).is_err() {
            return Ok(false);
        }
        let pending = self.pending_saved_tick_activation.get(&center);
        if completed.is_some() {
            ensure!(
                pending.is_none(),
                "completed saved ticks became pending again"
            );
        } else if pending.is_none() {
            ensure!(
                self.checked_chunk_preparation.get(&center) == Some(&source),
                "saved tick activation is missing"
            );
        }
        let stamp = self
            .world_data_packs
            .as_ref()
            .context("session data packs are not captured")?
            .stamp()
            .clone();
        let _lease = stamp.lock_current()?;
        let ticks = self.capture_saved_tick_queues()?;
        let expected = ticking_dependencies(center);
        ensure!(
            future.dependencies().len() == expected.len(),
            "saved ticking holder dependencies changed"
        );
        for ((position, dependency), expected_position) in future.dependencies().zip(expected) {
            ensure!(
                position == expected_position && dependency.result == Some(FullFutureResult::Full),
                "saved ticking holder dependencies are not FULL"
            );
            let chunk = self
                .world
                .chunks
                .get(&position)
                .or_else(|| self.parked_chunks.get(&position))
                .context("FULL neighbor is not available")?;
            ensure!(
                chunk.status.as_deref() == Some("minecraft:full"),
                "saved ticking neighbor is not FULL"
            );
            let current_source = self
                .world
                .saved_chunk_source(position)
                .context("FULL neighbor saved source is missing")?;
            if let Some(completed) = completed {
                ensure!(
                    completed.dependencies.get(&position) == Some(&current_source),
                    "completed postprocessing dependency changed"
                );
            }
            ensure!(
                ticks.blocks.container(position).is_some()
                    && ticks.fluids.container(position).is_some(),
                "FULL neighbor tick containers are no longer registered"
            );
        }
        let block_pending = ticks
            .blocks
            .container(center)
            .unwrap()
            .pending_saved()
            .is_some();
        let fluid_pending = ticks
            .fluids
            .container(center)
            .unwrap()
            .pending_saved()
            .is_some();
        ensure!(
            block_pending == pending.is_some() && fluid_pending == pending.is_some(),
            "saved ticking container activation changed"
        );
        if let Some(pending) = pending {
            self.plan_pending_saved_tick_activation(center, pending, self.scheduled_tick())?;
        }
        let activate = pending.is_some();
        // The capture only validates the indexes. Releasing its shared Arcs
        // lets an uncontended activation update them without cloning the full
        // registered-chunk maps on the simulation thread.
        drop(ticks);
        let dispatched = future.dispatch_prepared(
            |position| {
                if activate {
                    self.activate_pending_saved_ticks(position)?;
                    self.checked_chunk_preparation.insert(position, source);
                    self.rejected_chunk_preparation.remove(&position);
                    self.deferred_saved_postprocessing
                        .remove(&(position, source));
                    self.unresolved_chunk_preparation
                        .remove(&(position, Some(source)));
                    self.random_tick_revision = None;
                }
                Ok(())
            },
            |_| Ok(()),
            |_| Ok(()),
        )?;
        ensure!(dispatched, "saved ticking callback was not queued");
        Ok(true)
    }

    /// Apply a completed saved-chunk callback only when postprocessing made
    /// no block, lighting, entity, or new scheduling changes. The real holder
    /// future stays pending unless completed externally and otherwise becomes
    /// available only after both live tick queues have been activated. A
    /// no-effect result may outlive its captured tick: saved delays are
    /// unpacked at the current level time after rechecking the live queues.
    /// A captured partial save may include completed marks only after it
    /// rechecks the queues and every original FULL neighbor. The caller must
    /// preserve the actual holder callback and simulation tick order; surviving
    /// a later tick does not prove that dispatching later is correct.
    pub fn apply_no_effect_saved_ticking(
        &mut self,
        future: &mut crate::ticking_preparation::TickingPreparation,
        terrain: &GenerationTerrainStage,
        result: &crate::worldgen::saved_postprocessing::SavedTickingResult,
    ) -> Result<()> {
        let capture = result.verify_no_effect_live_callback(
            terrain,
            future,
            self.water_source_conversion,
            crate::worldgen::GeneratedLavaRules {
                fast_lava: self.fast_lava,
                source_conversion: self.lava_source_conversion,
            },
        )?;
        let stamp = capture
            .data_packs()
            .context("captured data packs are unavailable")?
            .stamp()
            .clone();
        let _read_lease = stamp.lock_current()?;
        self.verify_generation_terrain_stage(terrain)?;
        self.verify_no_effect_tick_environment(capture)?;
        let mut completion = Some(self.verify_ready_saved_ticking_input(future, terrain)?);
        let dispatched = future.dispatch_prepared(
            |position| {
                self.activate_pending_saved_ticks(position)?;
                self.mark_saved_ticking_completed(
                    position,
                    completion.take().expect("one saved ticking callback"),
                );
                Ok(())
            },
            |_| Ok(()),
            |_| Ok(()),
        )?;
        ensure!(dispatched, "saved ticking callback was not queued");
        Ok(())
    }

    /// Apply captured schedules and supported block changes at the original
    /// holder callback. The exact tick, queues, terrain and heightmaps must
    /// still match. Pending lighting and other gameplay effects must settle
    /// and be checked separately before a world can be saved.
    pub fn apply_scheduled_saved_ticking(
        &mut self,
        future: &mut crate::ticking_preparation::TickingPreparation,
        terrain: &GenerationTerrainStage,
        result: &crate::worldgen::saved_postprocessing::SavedTickingResult,
    ) -> Result<()> {
        let (capture, attempts, changes, entity_chunks) = result.verify_scheduled_live_callback(
            terrain,
            future,
            self.water_source_conversion,
            crate::worldgen::GeneratedLavaRules {
                fast_lava: self.fast_lava,
                source_conversion: self.lava_source_conversion,
            },
        )?;
        let stamp = capture
            .data_packs()
            .context("captured data packs are unavailable")?
            .stamp()
            .clone();
        let _read_lease = stamp.lock_current()?;
        self.verify_generation_terrain_stage(terrain)?;
        self.verify_saved_tick_queues(capture)?;
        let mut completion = Some(self.verify_ready_saved_ticking_input(future, terrain)?);
        self.verify_generation_block_entities(terrain, entity_chunks.iter().copied())?;
        let mut block_plan = Some(self.plan_postprocessing_blocks(terrain, result, changes)?);
        let center = future.center();
        let plan = self.plan_postprocessing_schedules(
            capture,
            center,
            attempts,
            result.region.ticks().next_sub_tick(),
        )?;
        let pending = self
            .pending_saved_tick_activation
            .get(&center)
            .context("saved chunk ticks are not pending")?;
        let (block_moves, fluid_moves, _, _) =
            self.plan_pending_saved_tick_activation(center, pending, self.scheduled_tick())?;
        let moved_blocks: BTreeSet<_> = block_moves.iter().map(|entry| entry.new).collect();
        let moved_fluids: BTreeSet<_> = fluid_moves.iter().map(|entry| entry.new).collect();
        ensure!(
            plan.blocks
                .iter()
                .all(|(order, _)| !moved_blocks.contains(order))
                && plan
                    .fluids
                    .iter()
                    .all(|(order, _)| !moved_fluids.contains(order)),
            "postprocessing schedule collides with a saved tick activation"
        );
        let dispatched = future.dispatch_prepared(
            |position| {
                // The background replay already computed the exact indexes.
                // Move the typed pending entries before installing new ones,
                // then swap in those indexes without cloning them on this thread.
                self.activate_pending_saved_ticks_inner(position, false)?;
                self.install_postprocessing_schedules(&plan);
                self.generated_block_order
                    .as_mut()
                    .expect("validated block index")
                    .queue = Arc::clone(&result.block_ticks);
                self.generated_fluid_order
                    .as_mut()
                    .expect("validated fluid index")
                    .queue = Arc::clone(&result.fluid_ticks);
                self.install_postprocessing_blocks(
                    block_plan.take().expect("one saved ticking callback"),
                );
                self.mark_saved_ticking_completed(
                    position,
                    completion.take().expect("one saved ticking callback"),
                );
                Ok(())
            },
            |_| Ok(()),
            |_| Ok(()),
        )?;
        ensure!(dispatched, "saved ticking callback was not queued");
        Ok(())
    }

    /// Reconcile an off-thread callback after the session has advanced. The
    /// terrain and active rules must still match; each schedule is replayed
    /// at the actual callback time with the current shared sub-tick counter.
    /// Changed duplicate or missing-container outcomes are rejected atomically.
    pub fn apply_rebased_scheduled_saved_ticking(
        &mut self,
        future: &mut crate::ticking_preparation::TickingPreparation,
        terrain: &GenerationTerrainStage,
        result: &crate::worldgen::saved_postprocessing::SavedTickingResult,
    ) -> Result<()> {
        let (capture, attempts, changes, entity_chunks) = result.verify_scheduled_live_callback(
            terrain,
            future,
            self.water_source_conversion,
            crate::worldgen::GeneratedLavaRules {
                fast_lava: self.fast_lava,
                source_conversion: self.lava_source_conversion,
            },
        )?;
        if self.verify_saved_tick_queues(capture).is_ok() {
            return self.apply_scheduled_saved_ticking(future, terrain, result);
        }
        if attempts.is_empty() && changes.is_empty() {
            return self.apply_no_effect_saved_ticking(future, terrain, result);
        }
        let stamp = capture
            .data_packs()
            .context("captured data packs are unavailable")?
            .stamp()
            .clone();
        let _read_lease = stamp.lock_current()?;
        self.verify_generation_terrain_stage(terrain)?;
        self.verify_no_effect_tick_environment(capture)?;
        let current = self.capture_saved_tick_queues()?;
        let center = future.center();
        let queues = current.rebase_postprocessing_schedules(
            capture,
            center,
            attempts,
            result.region.ticks().next_sub_tick(),
        )?;
        let mut completion = Some(self.verify_ready_saved_ticking_input(future, terrain)?);
        self.verify_generation_block_entities(terrain, entity_chunks.iter().copied())?;
        let mut block_plan = Some(self.plan_postprocessing_blocks(terrain, result, changes)?);
        let plan = self.plan_postprocessing_schedules(
            &current,
            center,
            &queues.attempts,
            queues.next_sub_tick,
        )?;
        let pending = self
            .pending_saved_tick_activation
            .get(&center)
            .context("saved chunk ticks are not pending")?;
        let (block_moves, fluid_moves, _, _) =
            self.plan_pending_saved_tick_activation(center, pending, self.scheduled_tick())?;
        let moved_blocks: BTreeSet<_> = block_moves.iter().map(|entry| entry.new).collect();
        let moved_fluids: BTreeSet<_> = fluid_moves.iter().map(|entry| entry.new).collect();
        ensure!(
            plan.blocks
                .iter()
                .all(|(order, _)| !moved_blocks.contains(order))
                && plan
                    .fluids
                    .iter()
                    .all(|(order, _)| !moved_fluids.contains(order)),
            "postprocessing schedule collides with a saved tick activation"
        );
        let dispatched = future.dispatch_prepared(
            |position| {
                self.activate_pending_saved_ticks_inner(position, false)?;
                self.install_postprocessing_schedules(&plan);
                self.generated_block_order
                    .as_mut()
                    .expect("validated block index")
                    .queue = Arc::clone(&queues.blocks);
                self.generated_fluid_order
                    .as_mut()
                    .expect("validated fluid index")
                    .queue = Arc::clone(&queues.fluids);
                self.install_postprocessing_blocks(
                    block_plan.take().expect("one saved ticking callback"),
                );
                self.mark_saved_ticking_completed(
                    position,
                    completion.take().expect("one saved ticking callback"),
                );
                Ok(())
            },
            |_| Ok(()),
            |_| Ok(()),
        )?;
        ensure!(dispatched, "saved ticking callback was not queued");
        Ok(())
    }

    fn plan_postprocessing_blocks(
        &self,
        terrain: &GenerationTerrainStage,
        result: &crate::worldgen::saved_postprocessing::SavedTickingResult,
        changes: &[native_persistence::poi::PoiBlockChange],
    ) -> Result<PostprocessingBlockPlan> {
        if changes.is_empty() {
            return Ok(PostprocessingBlockPlan {
                edits: Vec::new(),
                heightmaps: BTreeMap::new(),
            });
        }
        self.sky_lighting
            .capability()
            .context("postprocessing dimension sky-light capability is unavailable")?;
        self.verify_generation_spawn_heightmaps(terrain)?;
        let mut latest = BTreeMap::<[i32; 3], BlockState>::new();
        let mut positions = BTreeSet::new();
        let mut edits = Vec::with_capacity(changes.len());
        for change in changes {
            let [x, y, z] = change.position;
            ensure!(
                (self.bounds.min_y..self.bounds.max_y).contains(&y),
                "postprocessing edit is outside the dimension"
            );
            let position = glam::IVec3::new(x, y, z);
            let relative = glam::IVec3::new(
                x.checked_sub(self.origin.x)
                    .context("postprocessing X is outside the session")?,
                y.checked_sub(self.origin.y)
                    .context("postprocessing Y is outside the session")?,
                z.checked_sub(self.origin.z)
                    .context("postprocessing Z is outside the session")?,
            );
            let chunk = ChunkPos {
                x: x.div_euclid(16),
                z: z.div_euclid(16),
            };
            let section = i8::try_from(y.div_euclid(16))
                .context("postprocessing section is outside the session")?;
            let index = x.rem_euclid(16) as usize
                + z.rem_euclid(16) as usize * 16
                + y.rem_euclid(16) as usize * 256;
            let blocks = self
                .world
                .chunks
                .get(&chunk)
                .and_then(|chunk| chunk.sections.get(&section))
                .and_then(|section| section.blocks.as_ref())
                .context("postprocessing block section is not resident")?;
            let current = if let Some(previous) = latest.get(&change.position) {
                previous
            } else {
                self.world
                    .state(blocks[index])
                    .context("postprocessing block state is missing")?
            };
            ensure!(
                current == &change.expected,
                "live postprocessing block changed at {:?}",
                change.position
            );
            ensure!(
                change.expected != change.replacement,
                "postprocessing recorded an unchanged block"
            );
            latest.insert(change.position, change.replacement.clone());
            positions.insert(chunk);
            edits.push(PostprocessingBlockEdit {
                relative,
                position,
                chunk,
                section,
                index,
                expected: change.expected.clone(),
                replacement: change.replacement.clone(),
            });
        }
        let mut heightmaps = BTreeMap::new();
        for &position in &positions {
            if self.spawn_heightmaps.contains_key(&position) {
                let maps = result
                    .region
                    .heightmaps()
                    .get(&position)
                    .context("postprocessing heightmaps are unavailable")?;
                heightmaps.insert(position, Arc::new(maps.spawn_heightmaps()));
            }
        }
        Ok(PostprocessingBlockPlan { edits, heightmaps })
    }

    fn install_postprocessing_blocks(&mut self, plan: PostprocessingBlockPlan) {
        for edit in plan.edits {
            let id = self.intern_block(edit.replacement.clone());
            let old = self.world.chunks[&edit.chunk].sections[&edit.section]
                .blocks
                .as_ref()
                .expect("validated postprocessing section")[edit.index];
            debug_assert_eq!(self.world.state(old), Some(&edit.expected));
            self.apply_postprocessed_block_set(
                edit.relative,
                id,
                BlockSetCheck {
                    pos: edit.position,
                    chunk_pos: edit.chunk,
                    section_y: edit.section,
                    index: edit.index,
                    original: Some(old),
                    old,
                    original_state: Some(edit.expected),
                    replacement_state: edit.replacement,
                },
            );
        }
        if !plan.heightmaps.is_empty() {
            Arc::make_mut(&mut self.spawn_heightmaps).extend(plan.heightmaps);
        }
    }

    fn verify_ready_saved_ticking_input(
        &self,
        future: &crate::ticking_preparation::TickingPreparation,
        terrain: &GenerationTerrainStage,
    ) -> Result<CompletedSavedPostprocessing> {
        let center = future.center();
        let dependencies = crate::ticking_preparation::ticking_dependencies(center);
        ensure!(
            !self.completed_saved_postprocessing.contains_key(&center),
            "saved postprocessing is already recorded for this chunk"
        );
        ensure!(
            future.dependencies().map(|(pos, _)| pos).eq(dependencies),
            "saved ticking holder dependencies changed"
        );
        let mut sources = BTreeMap::new();
        for position in dependencies {
            let current = self
                .world
                .chunks
                .get(&position)
                .or_else(|| self.parked_chunks.get(&position))
                .context("FULL neighbor is not available")?;
            ensure!(
                current.status.as_deref() == Some("minecraft:full")
                    && terrain
                        .chunks
                        .get(&position)
                        .and_then(|chunk| chunk.live.as_ref())
                        .is_some_and(|captured| Arc::ptr_eq(captured, current)),
                "FULL neighbor changed during saved ticking preparation"
            );
            ensure!(
                self.generated_block_order
                    .as_ref()
                    .and_then(|order| order.queue.container(position))
                    .is_some()
                    && self
                        .generated_fluid_order
                        .as_ref()
                        .and_then(|order| order.queue.container(position))
                        .is_some(),
                "FULL neighbor tick containers are no longer registered"
            );
            let source = self
                .world
                .saved_chunk_source(position)
                .context("FULL neighbor saved source is missing")?;
            ensure!(
                terrain
                    .chunks
                    .get(&position)
                    .and_then(|chunk| chunk.saved_source)
                    == Some(source),
                "FULL neighbor saved source changed"
            );
            sources.insert(position, source);
        }
        ensure!(
            matches!(
                self.world.saved_block_entities.get(&center),
                Some(native_world::loaded::SavedBlockEntities::Empty)
            ) && !self.world.live_block_entities.contains_key(&center),
            "saved block entities need live reconciliation"
        );
        let source = self
            .world
            .saved_chunk_source(center)
            .context("saved chunk source is missing")?;
        let pending = self
            .pending_saved_tick_activation
            .get(&center)
            .context("saved chunk ticks are not pending")?;
        let (_, _, block_time, fluid_time) =
            self.plan_pending_saved_tick_activation(center, pending, self.scheduled_tick())?;
        ensure!(
            block_time == Some(self.game_time) && fluid_time == Some(self.game_time),
            "saved ticking clock changed"
        );
        Ok(CompletedSavedPostprocessing {
            source,
            dependencies: sources,
        })
    }

    fn mark_saved_ticking_completed(
        &mut self,
        position: ChunkPos,
        completion: CompletedSavedPostprocessing,
    ) {
        self.checked_chunk_preparation
            .insert(position, completion.source);
        self.rejected_chunk_preparation.remove(&position);
        self.deferred_saved_postprocessing
            .remove(&(position, completion.source));
        self.unresolved_chunk_preparation
            .remove(&(position, Some(completion.source)));
        let previous = self
            .completed_saved_postprocessing
            .insert(position, completion);
        debug_assert!(
            previous.is_none(),
            "saved postprocessing was already recorded"
        );
        self.tick_dirty_chunks.insert(position);
        self.random_tick_revision = None;
    }

    fn plan_postprocessing_schedules(
        &self,
        capture: &SavedTickQueueCapture,
        center: ChunkPos,
        attempts: &[CapturedTickAttempt],
        next_sub_tick: i64,
    ) -> Result<NewTickSchedules> {
        let dependencies = crate::ticking_preparation::ticking_dependencies(center);
        let mut block_sequence = self.block_tick_sequence;
        let mut fluid_sequence = self.fluid_sequence;
        let mut seen_blocks = BTreeSet::new();
        let mut seen_fluids = BTreeSet::new();
        let mut blocks = Vec::new();
        let mut fluids = Vec::new();
        for attempt in attempts {
            if attempt.outcome == ScheduleOutcome::MissingChunk {
                continue;
            }
            let tick = &attempt.tick;
            let pos = ChunkPos {
                x: tick.position[0].div_euclid(16),
                z: tick.position[2].div_euclid(16),
            };
            ensure!(
                dependencies.contains(&pos),
                "postprocessing schedules a chunk outside the captured FULL neighbors"
            );
            let due = i128::from(tick.trigger) - i128::from(capture.base_time);
            match attempt.registry {
                TickRegistry::Block => {
                    let entry = generated_block_key(tick)
                        .context("unsupported postprocessing block tick")?;
                    let pending = self.has_scheduled_block(entry);
                    if attempt.outcome == ScheduleOutcome::Duplicate {
                        ensure!(
                            pending || seen_blocks.contains(&entry.identity()),
                            "duplicate postprocessing block tick is absent from the session"
                        );
                        continue;
                    }
                    ensure!(
                        !pending && seen_blocks.insert(entry.identity()),
                        "postprocessing block tick conflicts with the session"
                    );
                    let order = (due, tick.priority, tick.sub_tick, block_sequence);
                    ensure!(
                        !self.has_block_order(entry, order),
                        "postprocessing block order is occupied"
                    );
                    block_sequence = block_sequence.wrapping_add(1);
                    blocks.push((order, entry));
                }
                TickRegistry::Fluid => {
                    let key = generated_fluid_key(tick)
                        .context("unsupported postprocessing fluid tick")?;
                    let pending = self.fluid_pending.contains(&key);
                    if attempt.outcome == ScheduleOutcome::Duplicate {
                        ensure!(
                            pending || seen_fluids.contains(&key),
                            "duplicate postprocessing fluid tick is absent from the session"
                        );
                        continue;
                    }
                    ensure!(
                        !pending && seen_fluids.insert(key),
                        "postprocessing fluid tick conflicts with the session"
                    );
                    let order = (due, tick.priority, tick.sub_tick, fluid_sequence);
                    ensure!(
                        !self.fluid_ticks.contains_key(&order),
                        "postprocessing fluid order is occupied"
                    );
                    fluid_sequence = fluid_sequence.wrapping_add(1);
                    fluids.push((order, key));
                }
            }
        }
        Ok(NewTickSchedules {
            blocks,
            fluids,
            next_sub_tick,
        })
    }

    fn has_scheduled_block(&self, entry: CollectedBlockTick) -> bool {
        match entry {
            CollectedBlockTick::Inert(key) => self.inert_block_pending.contains(&key),
            CollectedBlockTick::Sand(key) => self.sand_pending.contains(&key),
            CollectedBlockTick::Button(key) => self.button_pending.contains(&key),
            CollectedBlockTick::Soil(pos, kind) => {
                self.soil_pending.contains(&(pos.x, pos.y, pos.z, kind))
            }
            CollectedBlockTick::Lamp(key) => self.lamp_pending.contains(&key),
            CollectedBlockTick::Ice(key) => self.ice_pending.contains(&key),
            CollectedBlockTick::Bubble(key) => self.bubble_pending.contains(&key),
            CollectedBlockTick::Sensor(key) => self.sensor_pending.contains(&key),
            CollectedBlockTick::Leaf(key) => self.leaf_pending.contains(&key),
            CollectedBlockTick::Speleothem(key) => self.speleothem_pending.contains(&key),
        }
    }

    fn has_block_order(&self, entry: CollectedBlockTick, order: Order) -> bool {
        match entry {
            CollectedBlockTick::Inert(_) => self.inert_block_ticks.contains_key(&order),
            CollectedBlockTick::Sand(_) => self.sand_ticks.contains_key(&order),
            CollectedBlockTick::Button(_) => self.button_ticks.contains_key(&order),
            CollectedBlockTick::Soil(..) => self.soil_ticks.contains_key(&order),
            CollectedBlockTick::Lamp(_) => self.lamp_ticks.contains_key(&order),
            CollectedBlockTick::Ice(_) => self.ice_ticks.contains_key(&order),
            CollectedBlockTick::Bubble(_) => self.bubble_ticks.contains_key(&order),
            CollectedBlockTick::Sensor(_) => self.sensor_ticks.contains_key(&order),
            CollectedBlockTick::Leaf(_) => self.leaf_ticks.contains_key(&order),
            CollectedBlockTick::Speleothem(_) => self.speleothem_ticks.contains_key(&order),
        }
    }

    fn install_postprocessing_schedules(&mut self, plan: &NewTickSchedules) {
        for &(order, entry) in &plan.blocks {
            let (_, [x, _, z]) = entry.identity();
            self.mark_tick_chunk_dirty(x, z);
            match entry {
                CollectedBlockTick::Inert(key) => {
                    self.inert_block_pending.insert(key);
                    self.inert_block_ticks.insert(order, key);
                }
                CollectedBlockTick::Sand(key) => {
                    self.sand_pending.insert(key);
                    self.sand_ticks.insert(order, key);
                }
                CollectedBlockTick::Button(key) => {
                    self.button_pending.insert(key);
                    self.button_ticks.insert(order, key);
                }
                CollectedBlockTick::Soil(pos, kind) => {
                    self.soil_pending.insert((pos.x, pos.y, pos.z, kind));
                    self.soil_ticks.insert(order, (pos, kind));
                }
                CollectedBlockTick::Lamp(key) => {
                    self.lamp_pending.insert(key);
                    self.lamp_ticks.insert(order, key);
                }
                CollectedBlockTick::Ice(key) => {
                    self.ice_pending.insert(key);
                    self.ice_ticks.insert(order, key);
                }
                CollectedBlockTick::Bubble(key) => {
                    self.bubble_pending.insert(key);
                    self.bubble_ticks.insert(order, key);
                }
                CollectedBlockTick::Sensor(key) => {
                    self.sensor_pending.insert(key);
                    self.sensor_ticks.insert(order, key);
                }
                CollectedBlockTick::Leaf(key) => {
                    self.leaf_pending.insert(key);
                    self.leaf_ticks.insert(order, key);
                }
                CollectedBlockTick::Speleothem(key) => {
                    self.speleothem_pending.insert(key);
                    self.speleothem_ticks.insert(order, key);
                }
            }
        }
        for &(order, key) in &plan.fluids {
            self.mark_tick_chunk_dirty(key.x, key.z);
            self.fluid_pending.insert(key);
            self.fluid_ticks.insert(order, ScheduledFluid { key });
        }
        self.block_tick_sequence = self
            .block_tick_sequence
            .wrapping_add(plan.blocks.len() as u64);
        self.fluid_sequence = self.fluid_sequence.wrapping_add(plan.fluids.len() as u64);
        self.next_sub_tick = plan.next_sub_tick;
    }

    /// A callback proven to have no scheduled or world effects does not read
    /// the live queues. Other ticks may advance while it is prepared, but its
    /// session, data packs and indexed clock must still match.
    fn verify_no_effect_tick_environment(&self, captured: &SavedTickQueueCapture) -> Result<()> {
        let current_packs = self
            .world_data_packs
            .as_ref()
            .context("session data packs are not captured")?;
        let captured_packs = captured
            .packs
            .as_ref()
            .context("captured data packs are unavailable")?;
        ensure!(
            self.require_saved_chunk_sources
                && self.initial_game_time_set
                && !self.advancing_tick
                && Arc::ptr_eq(&self.generation_identity, &captured.session)
                && self.tick >= captured.tick
                && Arc::ptr_eq(current_packs.packs(), captured_packs.packs())
                && current_packs.selection() == captured_packs.selection()
                && current_packs.stamp().is_current(),
            "saved ticking session or data packs changed"
        );
        let blocks = self
            .generated_block_order
            .as_ref()
            .context("live block tick index is unavailable")?;
        let fluids = self
            .generated_fluid_order
            .as_ref()
            .context("live fluid tick index is unavailable")?;
        let time = i64::try_from(i128::from(captured.base_time) + self.scheduled_tick())
            .context("live tick clock is outside the indexed range")?;
        ensure!(
            blocks.base_time == captured.base_time
                && fluids.base_time == captured.base_time
                && time == self.game_time,
            "live tick indexes or clock changed"
        );
        Ok(())
    }

    /// Capture the current registered queues without cloning every tick on the
    /// simulation thread. Later mutations use copy-on-write per container.
    pub fn capture_saved_tick_queues(&self) -> Result<SavedTickQueueCapture> {
        ensure!(
            self.require_saved_chunk_sources && self.initial_game_time_set && !self.advancing_tick,
            "saved tick queues can only be captured at a session tick boundary"
        );
        let blocks = self
            .generated_block_order
            .as_ref()
            .context("live block tick index is unavailable")?;
        let fluids = self
            .generated_fluid_order
            .as_ref()
            .context("live fluid tick index is unavailable")?;
        ensure!(
            blocks.base_time == fluids.base_time,
            "live tick indexes use different clocks"
        );
        let time = i64::try_from(i128::from(blocks.base_time) + self.scheduled_tick())
            .context("live tick clock is outside the indexed range")?;
        ensure!(
            time == self.game_time,
            "live tick clock differs from level time"
        );
        ensure!(
            blocks.queue.registration_order() == fluids.queue.registration_order(),
            "live block and fluid registrations differ"
        );
        Ok(SavedTickQueueCapture {
            session: Arc::clone(&self.generation_identity),
            blocks: Arc::clone(&blocks.queue),
            fluids: Arc::clone(&fluids.queue),
            base_time: blocks.base_time,
            game_time: self.game_time,
            next_sub_tick: self.next_sub_tick,
            tick: self.tick,
            packs: self.world_data_packs.clone(),
        })
    }

    /// A completed worker result may only use this snapshot if neither the
    /// level clock nor either registered queue changed since capture.
    pub fn verify_saved_tick_queues(&self, captured: &SavedTickQueueCapture) -> Result<()> {
        ensure!(
            self.require_saved_chunk_sources
                && self.initial_game_time_set
                && !self.advancing_tick
                && Arc::ptr_eq(&self.generation_identity, &captured.session)
                && self.tick == captured.tick
                && self.game_time == captured.game_time
                && self.next_sub_tick == captured.next_sub_tick
                && match (&self.world_data_packs, &captured.packs) {
                    (Some(current), Some(previous)) => {
                        Arc::ptr_eq(current.packs(), previous.packs())
                            && current.selection() == previous.selection()
                            && current.stamp().is_current()
                    }
                    (None, None) => true,
                    _ => false,
                },
            "saved tick session or clock changed"
        );
        let blocks = self
            .generated_block_order
            .as_ref()
            .context("live block tick index is unavailable")?;
        let fluids = self
            .generated_fluid_order
            .as_ref()
            .context("live fluid tick index is unavailable")?;
        ensure!(
            blocks.base_time == captured.base_time
                && fluids.base_time == captured.base_time
                && Arc::ptr_eq(&blocks.queue, &captured.blocks)
                && Arc::ptr_eq(&fluids.queue, &captured.fluids),
            "saved tick queues changed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GameSession;

    fn session_with_captured_ticks() -> Result<(LoadedSession, ChunkPos, SavedTickQueueCapture)> {
        let mut session = super::super::tests::session();
        session.set_random_tick_speed(0);
        session
            .set_initial_game_time(100)
            .map_err(anyhow::Error::msg)?;
        session.require_saved_chunk_sources()?;
        let home = session.player_chunk().context("missing player chunk")?;
        ensure!(
            session.install_saved_tick_orders(&[home])? == (true, true),
            "fixture tick indexes were not installed"
        );
        let capture = session.capture_saved_tick_queues()?;
        Ok((session, home, capture))
    }

    fn saved_tick(kind: &str, position: [i32; 3], delay: i32) -> SavedTick {
        SavedTick {
            kind: kind.into(),
            position,
            delay,
            priority: 0,
        }
    }

    fn converted_ticks(
        pos: ChunkPos,
        blocks: Vec<SavedTick>,
        fluids: Vec<SavedTick>,
    ) -> Result<ConvertedChunkTicks> {
        Ok(ConvertedChunkTicks {
            blocks: ChunkTicks::from_saved(pos, blocks)?,
            fluids: ChunkTicks::from_saved(pos, fluids)?,
        })
    }

    #[test]
    fn generated_transfer_retains_pending_and_activated_ticks_with_their_indexes() -> Result<()> {
        let (mut session, home, capture) = session_with_captured_ticks()?;
        let neighbor = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let at = |chunk: ChunkPos, x| [chunk.x * 16 + x, 4, chunk.z * 16 + 1];
        let sand = saved_tick("minecraft:sand", at(home, 1), 3);
        let neighbor_sand = saved_tick("minecraft:sand", at(neighbor, 1), 7);
        let mut generated = RegionTicks::new_ordered(
            BTreeMap::from([(
                home,
                converted_ticks(
                    home,
                    vec![
                        sand.clone(),
                        sand.clone(),
                        saved_tick("minecraft:gravel", at(home, 2), 2),
                    ],
                    vec![saved_tick("minecraft:water", at(home, 1), 4)],
                )?,
            )]),
            100,
            0,
            &[home],
        )?;
        generated.begin_generated_replay()?;
        assert_eq!(
            generated.schedule(TickRegistry::Block, "sand", at(home, 1), 5, 0)?,
            ScheduleOutcome::Duplicate
        );
        assert_eq!(
            generated.schedule(TickRegistry::Block, "gravel", at(home, 3), 5, 0)?,
            ScheduleOutcome::Added
        );
        assert_eq!(
            generated.schedule(TickRegistry::Fluid, "flowing_water", at(home, 3), 5, 0)?,
            ScheduleOutcome::Added
        );
        assert_eq!(
            generated.schedule(TickRegistry::Block, "sand", at(neighbor, 1), 5, 0)?,
            ScheduleOutcome::MissingChunk
        );
        generated.register_chunk(
            neighbor,
            converted_ticks(
                neighbor,
                vec![neighbor_sand.clone(), neighbor_sand],
                vec![saved_tick("minecraft:water", at(neighbor, 1), 8)],
            )?,
        )?;
        generated.unpack_for_transfer_test(home)?;

        let replayed = capture.replay_generated_ticks(&generated)?;
        let transfer = replayed.prepare_transfer()?;
        assert!(Arc::ptr_eq(&transfer.history, &replayed.history));
        assert!(transfer.is_current(&replayed, &session));
        transfer.verify_live_sources(&replayed, &session)?;
        assert_eq!(transfer.next_sub_tick(), 4);
        assert_eq!(
            transfer
                .changes()
                .iter()
                .map(|change| change.position())
                .collect::<Vec<_>>(),
            [home, neighbor]
        );
        let existing = &transfer.changes()[0];
        assert!(existing.before().is_some());
        assert!(
            existing
                .before_typed
                .as_ref()
                .unwrap()
                .blocks
                .pending
                .as_ref()
                .unwrap()
                .is_empty()
        );
        assert!(existing.after_typed.blocks.pending.is_none());
        assert_eq!(existing.after_typed.blocks.queued.len(), 4);
        assert_eq!(existing.after_typed.fluids.queued.len(), 2);
        for (key, tick) in existing
            .after_typed
            .blocks
            .queued
            .iter()
            .zip(existing.after().blocks.queued_ticks())
        {
            assert_eq!(Some(*key), generated_block_key(tick));
        }
        for (key, tick) in existing
            .after_typed
            .fluids
            .queued
            .iter()
            .zip(existing.after().fluids.queued_ticks())
        {
            assert_eq!(Some(*key), generated_fluid_key(tick));
        }
        let created = &transfer.changes()[1];
        assert!(created.before().is_none());
        assert_eq!(
            created.after_typed.blocks.pending.as_ref().unwrap().len(),
            2
        );
        assert_eq!(
            created.after_typed.fluids.pending.as_ref().unwrap().len(),
            1
        );
        let pending_blocks = created.after_typed.blocks.pending.as_ref().unwrap();
        assert_eq!(pending_blocks[0], pending_blocks[1]);
        assert!(created.after_typed.blocks.queued.is_empty());
        for change in transfer.changes() {
            assert!(transfer.blocks.container(change.position()) == Some(&change.after().blocks));
            assert!(transfer.fluids.container(change.position()) == Some(&change.after().fluids));
        }
        let other_replay = capture.replay_generated_ticks(&generated)?;
        assert!(!transfer.is_current(&other_replay, &session));
        assert!(
            transfer
                .verify_live_sources(&other_replay, &session)
                .is_err()
        );
        let (other_session, _, _) = session_with_captured_ticks()?;
        assert!(!transfer.is_current(&replayed, &other_session));
        assert!(
            transfer
                .verify_live_sources(&replayed, &other_session)
                .is_err()
        );
        session.update(crate::TICK);
        assert!(!transfer.is_current(&replayed, &session));
        Ok(())
    }

    #[test]
    fn generated_transfer_keeps_worldgen_and_level_subticks_independent() -> Result<()> {
        let (mut session, home, capture) = session_with_captured_ticks()?;
        let at = |x| [home.x * 16 + x, 4, home.z * 16 + 1];
        let mut generated = RegionTicks::new(
            BTreeMap::from([(home, converted_ticks(home, vec![], vec![])?)]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        assert_eq!(
            generated.schedule_worldgen(TickRegistry::Block, "sand", at(1), 2, 0, 4)?,
            ScheduleOutcome::Added
        );
        assert_eq!(
            generated.schedule_worldgen(TickRegistry::Block, "sand", at(1), 7, 0, 5)?,
            ScheduleOutcome::Duplicate
        );
        generated.schedule(TickRegistry::Fluid, "water", at(2), 5, 0)?;
        generated.unpack_for_transfer_test(home)?;
        let replayed = capture.replay_generated_ticks(&generated)?;
        let transfer = replayed.prepare_transfer()?;
        assert_eq!(transfer.next_sub_tick(), 1);
        let change = transfer
            .changes()
            .iter()
            .find(|change| change.position() == home)
            .unwrap();
        assert!(change.after().blocks.queued_ticks().iter().any(|tick| {
            tick.kind == "minecraft:sand" && tick.trigger == 102 && tick.sub_tick == 4
        }));
        assert!(change.after().fluids.queued_ticks().iter().any(|tick| {
            tick.kind == "minecraft:water" && tick.trigger == 105 && tick.sub_tick == 0
        }));
        session.apply_generated_tick_transfer(&replayed, &transfer)?;
        assert_eq!(session.next_sub_tick, 1);
        Ok(())
    }

    #[test]
    fn generated_transfer_installs_active_and_pending_live_ticks() -> Result<()> {
        let (mut session, home, capture) = session_with_captured_ticks()?;
        let neighbor = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let at = |pos: ChunkPos, x| [pos.x * 16 + x, 4, pos.z * 16 + 1];
        let mut generated = RegionTicks::new_ordered(
            BTreeMap::from([(
                home,
                converted_ticks(
                    home,
                    vec![saved_tick("sand", at(home, 1), 3)],
                    vec![saved_tick("water", at(home, 1), 4)],
                )?,
            )]),
            100,
            0,
            &[home],
        )?;
        generated.begin_generated_replay()?;
        assert_eq!(
            generated.schedule(TickRegistry::Block, "gravel", at(home, 2), 5, 0)?,
            ScheduleOutcome::Added
        );
        assert_eq!(
            generated.schedule(TickRegistry::Fluid, "flowing_water", at(home, 2), 5, 0)?,
            ScheduleOutcome::Added
        );
        assert_eq!(
            generated.schedule(TickRegistry::Block, "sand", at(neighbor, 1), 1, 0)?,
            ScheduleOutcome::MissingChunk
        );
        generated.register_chunk(
            neighbor,
            converted_ticks(
                neighbor,
                vec![
                    saved_tick("sand", at(neighbor, 1), 7),
                    saved_tick("sand", at(neighbor, 1), 7),
                ],
                vec![saved_tick("water", at(neighbor, 1), 8)],
            )?,
        )?;
        generated.unpack_for_transfer_test(home)?;
        let replay = capture.replay_generated_ticks(&generated)?;
        let transfer = replay.prepare_transfer()?;
        let terrain_guard = session.capture_generation_terrain(&session.world, [neighbor])?;
        let heightmaps = BTreeMap::new();
        let mut neighbor_chunk = (**session.world.chunks.get(&home).unwrap()).clone();
        neighbor_chunk.position = neighbor;
        let mut source = session.world.as_ref().clone();
        source.chunks.insert(neighbor, Arc::new(neighbor_chunk));
        let new_state = source.intern_state(BlockState {
            name: "minecraft:diamond_block".into(),
            properties: BTreeMap::new(),
        });
        let target_chunk = Arc::make_mut(source.chunks.get_mut(&neighbor).unwrap());
        let (&section_y, section) = target_chunk
            .sections
            .iter_mut()
            .find(|(_, section)| section.blocks.is_some())
            .context("fixture has no blocks")?;
        Arc::make_mut(section).blocks.as_mut().unwrap()[0] = new_state;
        let old_state_count = session.world.state_count();
        let previous_world = Arc::clone(&session.world);
        let previous_ticks = session.capture_saved_tick_queues()?;
        let (mut terrain_observation, _) = session.begin_terrain_observation()?;
        assert!(
            session
                .apply_generated_tick_transfer(&replay, &transfer)
                .is_err()
        );
        assert!(
            session
                .apply_generated_tick_transfer_with_terrain(
                    &source,
                    &[neighbor, neighbor],
                    &terrain_guard,
                    &heightmaps,
                    &replay,
                    &transfer,
                )
                .is_err()
        );
        assert!(
            session
                .apply_generated_tick_transfer_with_terrain(
                    &source,
                    &[neighbor, home],
                    &terrain_guard,
                    &heightmaps,
                    &replay,
                    &transfer,
                )
                .is_err()
        );
        let mut wrong_dimension = source.clone();
        wrong_dimension.dimension = "minecraft:the_nether".into();
        assert!(
            session
                .apply_generated_tick_transfer_with_terrain(
                    &wrong_dimension,
                    &[neighbor],
                    &terrain_guard,
                    &heightmaps,
                    &replay,
                    &transfer,
                )
                .is_err()
        );
        let mut wrong_source = source.clone();
        wrong_source.saved_block_ticks.insert(
            neighbor,
            vec![SavedBlockTick {
                block: "minecraft:sand".into(),
                position: at(neighbor, 3),
                delay: 11,
                priority: 0,
            }],
        );
        assert!(
            session
                .apply_generated_tick_transfer_with_terrain(
                    &wrong_source,
                    &[neighbor],
                    &terrain_guard,
                    &heightmaps,
                    &replay,
                    &transfer,
                )
                .is_err()
        );
        let mut bad_states = source.clone();
        let broken = Arc::make_mut(bad_states.chunks.get_mut(&neighbor).unwrap());
        let section = broken
            .sections
            .values_mut()
            .find(|section| section.blocks.is_some())
            .unwrap();
        Arc::make_mut(section).blocks.as_mut().unwrap()[0] =
            native_world::loaded::BlockStateId(u32::MAX);
        assert!(
            session
                .apply_generated_tick_transfer_with_terrain(
                    &bad_states,
                    &[neighbor],
                    &terrain_guard,
                    &heightmaps,
                    &replay,
                    &transfer,
                )
                .is_err()
        );
        let mut missing_source = source.clone();
        missing_source.chunks.remove(&neighbor);
        assert!(
            session
                .apply_generated_tick_transfer_with_terrain(
                    &missing_source,
                    &[neighbor],
                    &terrain_guard,
                    &heightmaps,
                    &replay,
                    &transfer,
                )
                .is_err()
        );
        assert!(Arc::ptr_eq(&session.world, &previous_world));
        session.verify_saved_tick_queues(&previous_ticks)?;
        assert!(
            session
                .take_terrain_events(&mut terrain_observation)?
                .events()
                .is_empty()
        );
        session.apply_generated_tick_transfer_with_terrain(
            &source,
            &[neighbor],
            &terrain_guard,
            &heightmaps,
            &replay,
            &transfer,
        )?;
        let changes = session.take_terrain_events(&mut terrain_observation)?;
        assert!(matches!(
            &changes.events()[0].change,
            crate::observed_terrain::TerrainChange::Installed { chunks }
                if chunks.len() == 1
                    && chunks[0].position == neighbor
                    && chunks[0].before.is_none()
                    && Arc::ptr_eq(&chunks[0].after, &session.world.chunks[&neighbor])
        ));
        assert_eq!(changes.events().len(), 1);
        assert!(!previous_world.chunks.contains_key(&neighbor));
        assert!(session.world.chunks.contains_key(&neighbor));
        assert_eq!(
            session
                .world
                .block(neighbor.x * 16, i32::from(section_y) * 16, neighbor.z * 16)
                .unwrap()
                .name,
            "minecraft:diamond_block"
        );
        assert!(session.world.state_count() > old_state_count);
        assert_eq!(session.shapes.len(), session.world.state_count());

        assert!(!replay.is_current(&session));
        let current = session.capture_saved_tick_queues()?;
        assert_eq!(current.next_sub_tick(), 3);
        for position in [home, neighbor] {
            let expected = replay.ticks().chunk(position).unwrap();
            assert!(current.blocks.container(position) == Some(&expected.blocks));
            assert!(current.fluids.container(position) == Some(&expected.fluids));
        }
        assert!(!session.pending_saved_tick_activation.contains_key(&home));
        let pending = session
            .pending_saved_tick_activation
            .get(&neighbor)
            .unwrap();
        assert_eq!(pending.blocks.len(), 2);
        assert_eq!(pending.fluids.len(), 1);
        assert!(pending.source_blocks().is_empty());
        assert!(pending.source_fluids().is_empty());
        assert_eq!(session.sand_ticks.len(), 4);
        assert_eq!(session.fluid_ticks.len(), 3);
        assert!(session.tick_dirty_chunks.contains(&home));
        assert!(session.tick_dirty_chunks.contains(&neighbor));
        session.tick = 5;
        session.game_time = 105;
        session.activate_pending_saved_ticks(neighbor)?;
        assert!(
            !session
                .pending_saved_tick_activation
                .contains_key(&neighbor)
        );
        let expected = replay.ticks().chunk(neighbor).unwrap();
        let indexed = session.capture_saved_tick_queues()?;
        assert_eq!(
            indexed.blocks.container(neighbor).unwrap().activated(105),
            expected.blocks.activated(105)
        );
        assert_eq!(
            indexed.fluids.container(neighbor).unwrap().activated(105),
            expected.fluids.activated(105)
        );
        Ok(())
    }

    #[test]
    fn generated_terrain_and_ticks_replace_guarded_protochunk_atomically() -> Result<()> {
        use native_persistence::nbt::{NamedTag, Tag, TagType};
        use native_persistence::save::{
            MaterializedCapturedGeneration, MaterializedGeneratedChunk,
        };
        use native_persistence::world::{LoadedChunk, SavedEntityChunk, SavedPoiChunk};
        use native_world::loaded::SavedBlockEntities;

        let template = super::super::tests::session();
        let home = template.player_chunk().context("missing player chunk")?;
        let proto = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let missing = ChunkPos {
            x: home.x + 2,
            z: home.z,
        };
        let persistent = |pos: ChunkPos| native_persistence::world::ChunkPos { x: pos.x, z: pos.z };
        let at = |pos: ChunkPos, x| [pos.x * 16 + x, 4, pos.z * 16 + 1];
        let mut world = template.world.as_ref().clone();
        let mut chunk = (**world.chunks.get(&home).unwrap()).clone();
        chunk.position = proto;
        chunk.status = Some("minecraft:spawn".into());
        world.chunks.insert(proto, Arc::new(chunk));
        world.remember_saved_chunk_source(proto, [42; 32]);
        world
            .saved_block_entities
            .insert(proto, SavedBlockEntities::Empty);
        world.saved_block_ticks.insert(
            proto,
            vec![
                SavedBlockTick {
                    block: "minecraft:sand".into(),
                    position: at(proto, 1),
                    delay: 7,
                    priority: 0,
                },
                SavedBlockTick {
                    block: "minecraft:sand".into(),
                    position: at(proto, 1),
                    delay: 7,
                    priority: 0,
                },
            ],
        );
        world.saved_fluid_ticks.insert(
            proto,
            vec![SavedFluidTick {
                fluid: "minecraft:water".into(),
                position: at(proto, 1),
                delay: 8,
                priority: 0,
            }],
        );
        let mut session =
            LoadedSession::new(world, template.origin, template.bounds, template.player)
                .map_err(anyhow::Error::msg)?;
        session.set_random_tick_speed(0);
        session
            .set_initial_game_time(100)
            .map_err(anyhow::Error::msg)?;
        session.set_spawn_heightmap_tags(super::super::tests::test_heightmap_tags())?;
        let bounds = native_persistence::heightmap::HeightBounds {
            min_y: 0,
            max_y: 32,
        };
        let original_maps = native_persistence::heightmap::SpawnHeightmaps::from_first_available(
            bounds, &[1; 256], &[1; 256], &[1; 256],
        )?;
        let updated_maps = native_persistence::heightmap::SpawnHeightmaps::from_first_available(
            bounds, &[2; 256], &[2; 256], &[2; 256],
        )?;
        let original_entity = native_persistence::generated_chunk::assemble_entity_chunk(
            proto,
            &[Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:sheep".into())),
                ("custom".into(), Tag::Int(19)),
            ])],
        )?;
        let original_poi = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("Sections".into(), Tag::Compound(vec![])),
                ("custom".into(), Tag::Int(23)),
            ]),
        };
        let original_entities = Arc::new(SavedEntityChunk::from_document(
            original_entity.clone(),
            persistent(proto),
        )?);
        let original_poi_chunk = Arc::new(SavedPoiChunk::from_document(
            original_poi.clone(),
            persistent(proto),
        )?);
        session.set_initial_spawn_heightmaps(proto, original_maps.clone())?;
        session.set_initial_poi_chunk(
            proto,
            super::super::SavedPoiData::Present(Arc::clone(&original_poi_chunk)),
        )?;
        session.set_initial_entity_chunk(
            proto,
            super::super::SavedEntityData::Present(Arc::clone(&original_entities)),
        )?;
        session.require_saved_chunk_sources()?;
        ensure!(
            session.install_saved_tick_orders(&[home, proto])? == (true, true),
            "fixture tick indexes were not installed"
        );
        let capture = session.capture_saved_tick_queues()?;
        assert!(
            session
                .capture_generation_terrain(&session.world, [proto, missing])
                .is_err()
        );
        let terrain_guard = session
            .capture_generation_terrain_with_deferred_shapes_and_unstarted_ticks(
                &session.world,
                [proto, missing],
            )?;
        let poi_source = BTreeMap::from([
            (proto, Some(Arc::clone(&original_poi_chunk.document))),
            (missing, None),
        ]);
        let entity_source = BTreeMap::from([
            (proto, Some(Arc::clone(&original_entities.document))),
            (missing, None),
        ]);
        let poi_guard =
            session.capture_generation_poi_with_deferred_shapes_and_unstarted_ticks(&poi_source)?;
        let entity_guard = session.capture_generation_entities(&entity_source)?;
        let original_sand = session.sand_ticks.clone();
        session.sand_ticks.clear();
        assert!(session.verify_generation_terrain(&terrain_guard).is_err());
        assert!(session.verify_generation_poi(&poi_guard).is_err());
        session.sand_ticks = original_sand;
        let mut phantom = *session
            .sand_pending
            .iter()
            .next()
            .context("missing pending sand")?;
        phantom.x += 3;
        session.sand_pending.insert(phantom);
        assert!(session.verify_generation_terrain(&terrain_guard).is_err());
        session.sand_pending.remove(&phantom);
        session.verify_generation_terrain(&terrain_guard)?;
        session.verify_generation_poi(&poi_guard)?;
        let old_maps = Arc::clone(&session.spawn_heightmaps[&proto]);
        Arc::make_mut(&mut session.spawn_heightmaps).insert(proto, Arc::new(updated_maps.clone()));
        assert!(session.verify_generation_terrain(&terrain_guard).is_err());
        Arc::make_mut(&mut session.spawn_heightmaps).insert(proto, old_maps);
        session
            .pending_saved_tick_activation
            .get_mut(&proto)
            .unwrap()
            .registered_at += 1;
        assert!(session.verify_generation_terrain(&terrain_guard).is_err());
        session
            .pending_saved_tick_activation
            .get_mut(&proto)
            .unwrap()
            .registered_at -= 1;
        session.tick += 1;
        session.game_time += 1;
        session.verify_generation_terrain(&terrain_guard)?;
        session.verify_generation_poi(&poi_guard)?;
        session.tick -= 1;
        session.game_time -= 1;

        let mut generated = RegionTicks::new_ordered(
            BTreeMap::from([
                (home, converted_ticks(home, vec![], vec![])?),
                (
                    proto,
                    converted_ticks(
                        proto,
                        vec![
                            saved_tick("minecraft:sand", at(proto, 1), 7),
                            saved_tick("minecraft:sand", at(proto, 1), 7),
                        ],
                        vec![saved_tick("minecraft:water", at(proto, 1), 8)],
                    )?,
                ),
            ]),
            100,
            0,
            &[home, proto],
        )?;
        generated.begin_generated_replay()?;
        generated.register_chunk(missing, converted_ticks(missing, vec![], vec![])?)?;
        let replay = capture.replay_generated_ticks(&generated)?;
        let ordinary = replay.prepare_transfer()?;
        assert!(
            !ordinary
                .changes()
                .iter()
                .any(|change| change.position() == proto)
        );
        assert!(
            replay
                .prepare_transfer_for_targets(&[proto, proto])
                .is_err()
        );
        assert!(
            replay
                .prepare_transfer_for_targets(&[ChunkPos { x: 0, z: 0 }])
                .is_err()
        );
        let transfer = replay.prepare_transfer_for_targets(&[proto, missing])?;

        let previous_world = Arc::clone(&session.world);
        let previous_ticks = session.capture_saved_tick_queues()?;
        assert!(!transfer.matches_installed_queues(&previous_ticks));
        let mut source = session.world.as_ref().clone();
        Arc::make_mut(source.chunks.get_mut(&proto).unwrap()).status =
            Some("minecraft:full".into());
        source
            .live_block_entities
            .insert(proto, SavedBlockEntities::Empty);
        let mut new_chunk = (**source.chunks.get(&proto).unwrap()).clone();
        new_chunk.position = missing;
        source.chunks.insert(missing, Arc::new(new_chunk));
        source
            .live_block_entities
            .insert(missing, SavedBlockEntities::Empty);
        let maps = BTreeMap::from([
            (proto, updated_maps.clone()),
            (missing, updated_maps.clone()),
        ]);

        assert!(
            session
                .apply_generated_tick_transfer_with_terrain(
                    &source,
                    &[missing, proto],
                    &terrain_guard,
                    &BTreeMap::new(),
                    &replay,
                    &transfer,
                )
                .is_err()
        );

        let mut bad_source = source.clone();
        bad_source.remember_saved_chunk_source(proto, [43; 32]);
        assert!(
            session
                .apply_generated_tick_transfer_with_terrain(
                    &bad_source,
                    &[missing, proto],
                    &terrain_guard,
                    &maps,
                    &replay,
                    &transfer,
                )
                .is_err()
        );
        assert!(Arc::ptr_eq(&session.world, &previous_world));
        session.verify_saved_tick_queues(&previous_ticks)?;
        let point = at(missing, 1);
        let vector = |values: [f64; 3]| Tag::List {
            element_type: TagType::Double,
            values: values.into_iter().map(Tag::Double).collect(),
        };
        let entity = native_persistence::generated_chunk::assemble_entity_chunk(
            missing,
            &[
                Tag::Compound(vec![
                    ("id".into(), Tag::String("minecraft:cow".into())),
                    ("custom".into(), Tag::Int(37)),
                ]),
                Tag::Compound(vec![
                    ("id".into(), Tag::String("minecraft:item".into())),
                    ("UUID".into(), Tag::IntArray(vec![0, 0, 0, 37])),
                    (
                        "Pos".into(),
                        vector([
                            f64::from(point[0]) + 0.5,
                            f64::from(point[1]),
                            f64::from(point[2]) + 0.5,
                        ]),
                    ),
                    ("Motion".into(), vector([0.0; 3])),
                    (
                        "Item".into(),
                        Tag::Compound(vec![
                            ("id".into(), Tag::String("minecraft:stone".into())),
                            ("count".into(), Tag::Int(1)),
                        ]),
                    ),
                ]),
            ],
        )?;
        let poi = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                (
                    "Sections".into(),
                    Tag::Compound(vec![(
                        "0".into(),
                        Tag::Compound(vec![
                            ("Valid".into(), Tag::Byte(1)),
                            (
                                "Records".into(),
                                Tag::List {
                                    element_type: TagType::Compound,
                                    values: vec![Tag::Compound(vec![
                                        ("pos".into(), Tag::IntArray(at(missing, 1).to_vec())),
                                        ("type".into(), Tag::String("minecraft:home".into())),
                                        ("free_tickets".into(), Tag::Int(1)),
                                    ])],
                                },
                            ),
                        ]),
                    )]),
                ),
            ]),
        };
        let entities = Arc::new(SavedEntityChunk::from_document(
            entity.clone(),
            persistent(missing),
        )?);
        let generated_poi = Arc::new(SavedPoiChunk::from_document(
            poi.clone(),
            persistent(missing),
        )?);
        let mut runtime = MaterializedCapturedGeneration {
            world: source.clone(),
            chunks: [proto, missing]
                .into_iter()
                .map(|position| {
                    let key = persistent(position);
                    let terrain = Arc::new(LoadedChunk {
                        position: key,
                        data_version: 5023,
                        status: Some("minecraft:full".into()),
                        document: Arc::new(NamedTag {
                            name: "".into(),
                            value: Tag::Compound(vec![]),
                        }),
                        sections: vec![],
                    });
                    (
                        key,
                        MaterializedGeneratedChunk {
                            terrain,
                            source_terrain: None,
                            entities: Some(if position == missing {
                                Arc::clone(&entities)
                            } else {
                                Arc::clone(&original_entities)
                            }),
                            source_entities: (position == proto)
                                .then(|| Arc::clone(&original_entities)),
                            poi: Some(if position == missing {
                                Arc::clone(&generated_poi)
                            } else {
                                Arc::clone(&original_poi_chunk)
                            }),
                            source_poi: (position == proto)
                                .then(|| Arc::clone(&original_poi_chunk)),
                        },
                    )
                })
                .collect(),
        };
        let targets = [missing, proto];
        macro_rules! apply {
            () => {
                session.apply_generated_initial_chunks_with_sidecars(
                    super::super::GeneratedInitialChunkInputs {
                        generated: &runtime,
                        positions: &targets,
                        terrain: &terrain_guard,
                        entities: &entity_guard,
                        poi: &poi_guard,
                        heightmaps: &maps,
                    },
                    &replay,
                    &transfer,
                )
            };
        }
        // An unloaded chunk's source must also match the original capture.
        runtime
            .chunks
            .get_mut(&persistent(missing))
            .unwrap()
            .source_poi = Some(Arc::clone(&generated_poi));
        assert!(apply!().is_err());
        runtime
            .chunks
            .get_mut(&persistent(missing))
            .unwrap()
            .source_poi = None;
        let proto_output = runtime.chunks.get_mut(&persistent(proto)).unwrap();
        proto_output.source_entities = Some(Arc::clone(&entities));
        assert!(apply!().is_err());
        let proto_output = runtime.chunks.get_mut(&persistent(proto)).unwrap();
        proto_output.source_entities = Some(Arc::clone(&original_entities));
        proto_output.entities = None;
        assert!(apply!().is_err());
        let proto_output = runtime.chunks.get_mut(&persistent(proto)).unwrap();
        proto_output.entities = Some(Arc::clone(&original_entities));
        proto_output.poi = None;
        assert!(apply!().is_err());
        runtime.chunks.get_mut(&persistent(proto)).unwrap().poi =
            Some(Arc::clone(&original_poi_chunk));
        session.item_chunks_seen.insert(missing);
        assert!(apply!().is_err());
        session.item_chunks_seen.remove(&missing);
        let mut invalid = (*entities).clone();
        invalid.document = Arc::new(NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![]),
        });
        runtime
            .chunks
            .get_mut(&persistent(missing))
            .unwrap()
            .entities = Some(Arc::new(invalid));
        assert!(apply!().is_err());
        runtime
            .chunks
            .get_mut(&persistent(missing))
            .unwrap()
            .entities = Some(entities);
        let mut invalid_poi = (*generated_poi).clone();
        invalid_poi.document = Arc::new(NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![]),
        });
        runtime.chunks.get_mut(&persistent(missing)).unwrap().poi = Some(Arc::new(invalid_poi));
        assert!(apply!().is_err());
        runtime.chunks.get_mut(&persistent(missing)).unwrap().poi =
            Some(Arc::clone(&generated_poi));
        assert!(Arc::ptr_eq(&session.world, &previous_world));
        session.verify_saved_tick_queues(&previous_ticks)?;
        session.verify_generation_entities(&entity_guard)?;
        session.verify_generation_poi(&poi_guard)?;
        assert!(!session.uncommitted_generated_sidecars);
        apply!()?;
        match session.saved_entity_chunk(proto) {
            Some(super::super::SavedEntityData::Present(actual)) => {
                assert_eq!(actual.document.as_ref(), &original_entity);
            }
            _ => panic!("original entity sidecar was not retained"),
        }
        match session.saved_poi_chunk(proto) {
            Some(super::super::SavedPoiData::Present(actual)) => {
                assert_eq!(actual.document.as_ref(), &original_poi);
            }
            _ => panic!("original POI sidecar was not retained"),
        }
        match session.saved_entity_chunk(missing) {
            Some(super::super::SavedEntityData::Present(actual)) => {
                assert_eq!(actual.document.as_ref(), &entity);
            }
            _ => panic!("generated entity sidecar was not retained"),
        }
        match session.saved_poi_chunk(missing) {
            Some(super::super::SavedPoiData::Present(actual)) => {
                assert_eq!(actual.document.as_ref(), &poi);
                assert_eq!(actual.sections[&0].records[0].position, at(missing, 1));
            }
            _ => panic!("generated POI sidecar was not retained"),
        }
        assert!(
            session
                .validate_saved_chunk_preparation()
                .unwrap_err()
                .to_string()
                .contains("sidecars")
        );
        #[cfg(windows)]
        {
            let (_directory, reader, _other) = super::super::tests::locked_session_for_save();
            assert!(
                session
                    .bind_saved_world_session(
                        reader
                            .session_guard()
                            .context("fixture has no session guard")?,
                    )
                    .is_err()
            );
        }
        assert_eq!(
            previous_world.chunks[&proto].status.as_deref(),
            Some("minecraft:spawn")
        );
        assert!(!previous_world.chunks.contains_key(&missing));
        assert_eq!(
            session.world.chunks[&proto].status.as_deref(),
            Some("minecraft:full")
        );
        assert!(session.world.chunks.contains_key(&missing));
        assert_eq!(session.world.saved_chunk_source(proto), Some([42; 32]));
        assert_eq!(session.world.saved_block_ticks[&proto].len(), 2);
        assert_eq!(session.world.saved_block_ticks[&proto][0].delay, 7);
        assert_eq!(session.world.saved_fluid_ticks[&proto][0].delay, 8);
        assert_eq!(
            session.world.visible_block_entities(&proto),
            Some(&SavedBlockEntities::Empty)
        );
        assert_eq!(session.spawn_heightmaps[&proto].as_ref(), &updated_maps);
        assert_eq!(session.spawn_heightmaps[&missing].as_ref(), &updated_maps);
        let current = session.capture_saved_tick_queues()?;
        assert!(transfer.matches_installed_queues(&current));
        for position in [home, proto, missing] {
            let expected = replay.ticks().chunk(position).unwrap();
            assert!(current.blocks.container(position) == Some(&expected.blocks));
            assert!(current.fluids.container(position) == Some(&expected.fluids));
        }
        assert!(session.dropped_items.snapshot().is_empty());
        session.activate_saved_entities();
        assert_eq!(session.dropped_items.snapshot().len(), 1);
        assert_eq!(
            session.dropped_items.snapshot()[0].position.x.floor() as i32,
            point[0]
        );
        assert!(session.prepared_saved_entities.is_empty());
        Ok(())
    }

    #[test]
    fn generated_pending_ticks_keep_the_original_saved_source() -> Result<()> {
        let template = super::super::tests::session();
        let home = template.player_chunk().unwrap();
        let at = |x| [home.x * 16 + x, 4, home.z * 16 + 1];
        let original = SavedBlockTick {
            block: "minecraft:sand".into(),
            position: at(1),
            delay: 5,
            priority: 0,
        };
        let mut world = template.world.as_ref().clone();
        world
            .saved_block_ticks
            .insert(home, vec![original.clone(), original.clone()]);
        let mut session =
            LoadedSession::new(world, template.origin, template.bounds, template.player)
                .map_err(anyhow::Error::msg)?;
        session
            .set_initial_game_time(100)
            .map_err(anyhow::Error::msg)?;
        session.require_saved_chunk_sources()?;
        assert_eq!(session.install_saved_tick_orders(&[home])?, (true, true));
        session.tick = 5;
        session.game_time = 105;
        let capture = session.capture_saved_tick_queues()?;
        let mut generated = RegionTicks::new(
            BTreeMap::from([(
                home,
                converted_ticks(
                    home,
                    vec![
                        saved_tick("sand", at(1), 5),
                        saved_tick("sand", at(1), 5),
                        saved_tick("gravel", at(2), 3),
                    ],
                    vec![saved_tick("water", at(3), 7)],
                )?,
            )]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        let replay = capture.replay_generated_ticks(&generated)?;
        let transfer = replay.prepare_transfer()?;
        session.apply_generated_tick_transfer(&replay, &transfer)?;
        let pending = session.pending_saved_tick_activation.get(&home).unwrap();
        assert_eq!(pending.registered_at, 5);
        assert_eq!(pending.blocks.len(), 3);
        assert_eq!(pending.fluids.len(), 1);
        assert_eq!(
            pending.source_blocks(),
            &[original.clone(), original.clone()]
        );
        assert!(pending.source_fluids().is_empty());
        assert_eq!(
            session.world.saved_block_ticks.get(&home).unwrap(),
            &vec![original.clone(), original]
        );
        assert!(session.world.saved_fluid_ticks.get(&home).is_none());
        session.validate_unstarted_saved_ticks(home)?;
        assert!(
            format!("{:#}", session.draft_block_ticks(home).unwrap_err())
                .contains("generated pending ticks")
        );
        assert!(
            format!("{:#}", session.draft_fluid_ticks(home).unwrap_err())
                .contains("generated pending ticks")
        );

        session.tick = 10;
        session.game_time = 110;
        let pending = session.pending_saved_tick_activation.get(&home).unwrap();
        let mut typed_blocks = pending.blocks.clone();
        for tick in &mut typed_blocks {
            tick.delay -= 5;
        }
        let mut typed_fluids = pending.fluids.clone();
        for tick in &mut typed_fluids {
            tick.delay -= 5;
        }
        let saved_blocks = pending.blocks.clone();
        let saved_fluids = pending.fluids.clone();
        let capture = session.capture_saved_tick_queues()?;
        assert_eq!(
            session.pack_pending_saved_block_ticks(
                home,
                typed_blocks,
                vec![-3, -2, -1],
                &capture
            )?,
            saved_blocks
        );
        assert_eq!(
            session.pack_pending_saved_fluid_ticks(home, typed_fluids, vec![-1], &capture)?,
            saved_fluids
        );
        session.activate_pending_saved_ticks(home)?;
        assert!(!session.pending_saved_tick_activation.contains_key(&home));
        let sand: Vec<_> = session
            .sand_ticks
            .iter()
            .filter(|(_, key)| key.kind == crate::falling_block::FallingKind::Sand)
            .collect();
        let gravel: Vec<_> = session
            .sand_ticks
            .iter()
            .filter(|(_, key)| key.kind == crate::falling_block::FallingKind::Gravel)
            .collect();
        assert_eq!(sand.len(), 2);
        assert!(sand.iter().all(|(order, _)| order.0 == 15));
        assert_eq!(gravel.len(), 1);
        assert_eq!(gravel[0].0.0, 13);
        assert!(session.fluid_ticks.keys().all(|order| order.0 == 17));
        Ok(())
    }

    #[test]
    fn generated_transfer_rejects_missing_terrain_without_changing_live_queues() -> Result<()> {
        let (mut session, home, capture) = session_with_captured_ticks()?;
        let neighbor = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let mut generated = RegionTicks::new(
            BTreeMap::from([(home, converted_ticks(home, vec![], vec![])?)]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        generated.register_chunk(
            neighbor,
            converted_ticks(
                neighbor,
                vec![saved_tick(
                    "sand",
                    [neighbor.x * 16 + 1, 4, neighbor.z * 16 + 1],
                    3,
                )],
                vec![],
            )?,
        )?;
        let replay = capture.replay_generated_ticks(&generated)?;
        let transfer = replay.prepare_transfer()?;
        let random = session.level_random.state();
        assert!(
            session
                .apply_generated_tick_transfer(&replay, &transfer)
                .is_err()
        );
        assert!(session.verify_saved_tick_queues(&capture).is_ok());
        assert!(session.sand_ticks.is_empty());
        assert!(session.sand_pending.is_empty());
        assert!(
            !session
                .pending_saved_tick_activation
                .contains_key(&neighbor)
        );
        assert_eq!(session.next_sub_tick, 0);
        assert_eq!(session.level_random.state(), random);

        let mut neighbor_chunk = (**session.world.chunks.get(&home).unwrap()).clone();
        neighbor_chunk.position = neighbor;
        let world = Arc::make_mut(&mut session.world);
        world.chunks.insert(neighbor, Arc::new(neighbor_chunk));
        let source = SavedBlockTick {
            block: "minecraft:gravel".into(),
            position: [neighbor.x * 16 + 1, 4, neighbor.z * 16 + 1],
            delay: 3,
            priority: 0,
        };
        world
            .saved_block_ticks
            .insert(neighbor, vec![source.clone()]);
        assert!(
            session
                .apply_generated_tick_transfer(&replay, &transfer)
                .is_err()
        );
        assert_eq!(session.world.saved_block_ticks[&neighbor], vec![source]);
        assert!(session.verify_saved_tick_queues(&capture).is_ok());
        assert!(session.sand_ticks.is_empty());
        Arc::make_mut(&mut session.world)
            .saved_block_ticks
            .remove(&neighbor);
        session.apply_generated_tick_transfer(&replay, &transfer)?;
        assert_eq!(session.sand_ticks.len(), 1);
        assert!(
            session
                .pending_saved_tick_activation
                .contains_key(&neighbor)
        );
        Ok(())
    }

    #[test]
    fn generated_transfer_requires_locked_world_data_packs() -> Result<()> {
        let (_directory, reader, mut session) = super::super::tests::locked_session_for_save();
        let home = session.player_chunk().unwrap();
        session
            .set_initial_game_time(100)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(session.install_saved_tick_orders(&[home])?, (true, true));
        let capture = session.capture_saved_tick_queues()?;
        let mut generated = RegionTicks::new(
            BTreeMap::from([(
                home,
                converted_ticks(
                    home,
                    vec![saved_tick("sand", [home.x * 16 + 1, 4, home.z * 16 + 1], 3)],
                    vec![],
                )?,
            )]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        let replay = capture.replay_generated_ticks(&generated)?;
        let result = session.apply_generated_tick_transfer(&replay, &replay.prepare_transfer()?);
        assert!(format!("{:#}", result.unwrap_err()).contains("data-pack snapshot"));
        assert!(session.verify_saved_tick_queues(&capture).is_ok());
        assert!(session.sand_ticks.is_empty());
        assert!(session.tick_dirty_chunks.is_empty());

        session.bind_world_data_packs(reader.capture_world_data_packs()?)?;
        let capture = session.capture_saved_tick_queues()?;
        let replay = capture.replay_generated_ticks(&generated)?;
        session.apply_generated_tick_transfer(&replay, &replay.prepare_transfer()?)?;
        assert_eq!(session.sand_ticks.len(), 1);
        Ok(())
    }

    #[test]
    fn generated_transfer_rejects_a_stale_locked_world_snapshot() -> Result<()> {
        let (_directory, reader, mut session) = super::super::tests::locked_session_for_save();
        let home = session.player_chunk().unwrap();
        session
            .set_initial_game_time(100)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(session.install_saved_tick_orders(&[home])?, (true, true));
        session.bind_world_data_packs(reader.capture_world_data_packs()?)?;
        let capture = session.capture_saved_tick_queues()?;
        let mut generated = RegionTicks::new(
            BTreeMap::from([(
                home,
                converted_ticks(
                    home,
                    vec![saved_tick("sand", [home.x * 16 + 1, 4, home.z * 16 + 1], 3)],
                    vec![],
                )?,
            )]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        let replay = capture.replay_generated_ticks(&generated)?;
        let transfer = replay.prepare_transfer()?;
        drop(reader.session_guard().unwrap().acquire_write()?);
        assert!(
            session
                .apply_generated_tick_transfer(&replay, &transfer)
                .is_err()
        );
        assert!(session.sand_ticks.is_empty());
        assert!(session.tick_dirty_chunks.is_empty());
        assert_eq!(session.next_sub_tick, 0);
        Ok(())
    }

    #[test]
    fn generated_transfer_installs_every_supported_typed_queue() -> Result<()> {
        let kinds = [
            "minecraft:air",
            "minecraft:sand",
            "minecraft:oak_button",
            "minecraft:farmland",
            "minecraft:redstone_lamp",
            "minecraft:frosted_ice",
            "minecraft:sculk_sensor",
            "minecraft:water",
            "minecraft:oak_leaves",
            "minecraft:pointed_dripstone",
        ];
        for activated in [false, true] {
            let (mut session, home, capture) = session_with_captured_ticks()?;
            session.block_tick_sequence = u64::MAX;
            session.fluid_sequence = u64::MAX;
            let position = |index| [home.x * 16 + index + 1, 4, home.z * 16 + 1];
            let blocks = kinds
                .iter()
                .enumerate()
                .map(|(index, kind)| saved_tick(kind, position(index as i32), 3))
                .collect();
            let fluids = [
                "minecraft:water",
                "minecraft:flowing_water",
                "minecraft:lava",
                "minecraft:flowing_lava",
            ]
            .iter()
            .enumerate()
            .map(|(index, kind)| saved_tick(kind, position(index as i32), 5))
            .collect();
            let mut generated = RegionTicks::new(
                BTreeMap::from([(home, converted_ticks(home, blocks, fluids)?)]),
                100,
                0,
            )?;
            generated.begin_generated_replay()?;
            if activated {
                generated.unpack_for_transfer_test(home)?;
            }
            let replay = capture.replay_generated_ticks(&generated)?;
            session.apply_generated_tick_transfer(&replay, &replay.prepare_transfer()?)?;
            assert_eq!(session.inert_block_ticks.len(), 1);
            assert_eq!(session.sand_ticks.len(), 1);
            assert_eq!(session.button_ticks.len(), 1);
            assert_eq!(session.soil_ticks.len(), 1);
            assert_eq!(session.lamp_ticks.len(), 1);
            assert_eq!(session.ice_ticks.len(), 1);
            assert_eq!(session.sensor_ticks.len(), 1);
            assert_eq!(session.bubble_ticks.len(), 1);
            assert_eq!(session.leaf_ticks.len(), 1);
            assert_eq!(session.speleothem_ticks.len(), 1);
            assert_eq!(session.fluid_ticks.len(), 4);
            assert_eq!(session.block_tick_sequence, 9);
            assert_eq!(session.fluid_sequence, 3);
            assert_eq!(
                session.pending_saved_tick_activation.contains_key(&home),
                !activated
            );
            if !activated {
                session.validate_unstarted_saved_ticks(home)?;
                session.activate_pending_saved_ticks(home)?;
            }
            let current = session.capture_saved_tick_queues()?;
            let expected = replay.ticks().chunk(home).unwrap();
            assert_eq!(
                current.blocks.container(home).unwrap().activated(100),
                expected.blocks.activated(100)
            );
            assert_eq!(
                current.fluids.container(home).unwrap().activated(100),
                expected.fluids.activated(100)
            );
        }
        Ok(())
    }

    #[test]
    fn generated_transfer_preserves_other_chunks_when_sequence_wraps_into_a_live_order()
    -> Result<()> {
        let template = super::super::tests::session();
        let home = template.player_chunk().unwrap();
        let neighbor = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let mut world = template.world.as_ref().clone();
        let mut neighbor_chunk = (**world.chunks.get(&home).unwrap()).clone();
        neighbor_chunk.position = neighbor;
        world.chunks.insert(neighbor, Arc::new(neighbor_chunk));
        let neighbor_position = [neighbor.x * 16 + 1, 4, neighbor.z * 16 + 1];
        world.saved_block_ticks.insert(
            neighbor,
            vec![SavedBlockTick {
                block: "minecraft:sand".into(),
                position: neighbor_position,
                delay: 3,
                priority: 0,
            }],
        );
        let mut session =
            LoadedSession::new(world, template.origin, template.bounds, template.player)
                .map_err(anyhow::Error::msg)?;
        session
            .set_initial_game_time(100)
            .map_err(anyhow::Error::msg)?;
        session.require_saved_chunk_sources()?;
        assert_eq!(
            session.install_saved_tick_orders(&[neighbor, home])?,
            (true, true)
        );
        let existing = *session.sand_ticks.first_key_value().unwrap().0;
        session.block_tick_sequence = existing.3;
        let capture = session.capture_saved_tick_queues()?;
        let home_position = [home.x * 16 + 1, 4, home.z * 16 + 1];
        let mut generated = RegionTicks::new(
            BTreeMap::from([(
                home,
                converted_ticks(home, vec![saved_tick("sand", home_position, 3)], vec![])?,
            )]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        let replay = capture.replay_generated_ticks(&generated)?;
        session.apply_generated_tick_transfer(&replay, &replay.prepare_transfer()?)?;
        assert_eq!(session.sand_ticks.len(), 2);
        assert_eq!(session.sand_ticks[&existing].x, neighbor_position[0]);
        assert!(
            session
                .sand_ticks
                .values()
                .any(|key| key.x == home_position[0])
        );
        assert_eq!(session.sand_pending.len(), 2);
        assert_eq!(session.block_tick_sequence, existing.3.wrapping_add(2));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn applied_generated_ticks_match_java_saved_and_execution_order() -> Result<()> {
        let template = super::super::tests::session();
        let original_position = template.player_chunk().unwrap();
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let mut world = template.world.as_ref().clone();
        let mut original_chunk = (*world.chunks.remove(&original_position).unwrap()).clone();
        original_chunk.position = first;
        let mut second_chunk = original_chunk.clone();
        second_chunk.position = second;
        world.chunks.insert(first, Arc::new(original_chunk));
        world.chunks.insert(second, Arc::new(second_chunk));
        world.saved_block_ticks.insert(
            first,
            vec![SavedBlockTick {
                block: "minecraft:sand".into(),
                position: [1, 4, 1],
                delay: 3,
                priority: 0,
            }],
        );
        world.remember_saved_chunk_source(first, [1; 32]);
        world.remember_saved_chunk_source(second, [2; 32]);
        let mut session =
            LoadedSession::new(world, glam::IVec3::ZERO, template.bounds, template.player)
                .map_err(anyhow::Error::msg)?;
        session
            .set_initial_game_time(220)
            .map_err(anyhow::Error::msg)?;
        session.require_saved_chunk_sources()?;
        assert_eq!(
            session.install_saved_tick_orders(&[second, first])?,
            (true, true)
        );
        session.checked_chunk_preparation.insert(first, [1; 32]);
        session.checked_chunk_preparation.insert(second, [2; 32]);
        session.next_sub_tick = 700;
        let capture = session.capture_saved_tick_queues()?;
        let mut generated = RegionTicks::new(
            BTreeMap::from([(
                first,
                converted_ticks(
                    first,
                    vec![
                        saved_tick("sand", [1, 4, 1], 3),
                        SavedTick {
                            kind: "minecraft:gravel".into(),
                            position: [4, 4, 1],
                            delay: 0,
                            priority: -1,
                        },
                    ],
                    vec![],
                )?,
            )]),
            100,
            20,
        )?;
        generated.begin_generated_replay()?;
        assert_eq!(
            generated.schedule(TickRegistry::Block, "sand", [1, 4, 1], 4, 0)?,
            ScheduleOutcome::Duplicate
        );
        generated.schedule(TickRegistry::Fluid, "water", [2, 4, 1], 3, 0)?;
        generated.schedule(TickRegistry::Block, "red_sand", [3, 4, 1], 2, 0)?;
        generated.register_chunk(second, converted_ticks(second, vec![], vec![])?)?;
        generated.schedule(TickRegistry::Block, "gravel", [17, 4, 1], 4, 0)?;
        generated.schedule(TickRegistry::Fluid, "water", [18, 4, 1], 1, 0)?;
        generated.unpack_for_transfer_test(first)?;
        generated.unpack_for_transfer_test(second)?;
        let replay = capture.replay_generated_ticks(&generated)?;
        session.apply_generated_tick_transfer(&replay, &replay.prepare_transfer()?)?;
        let mut actual = vec![format!("counter {}", session.next_sub_tick)];
        for (label, position) in [("B0", first), ("B1", second)] {
            let mut line = label.to_owned();
            for tick in session.draft_block_ticks(position)? {
                line.push_str(&format!(
                    " {}/{},{},{}/{}/{}",
                    tick.block,
                    tick.position[0],
                    tick.position[1],
                    tick.position[2],
                    tick.delay,
                    tick.priority
                ));
            }
            actual.push(line);
        }
        for (label, position) in [("F0", first), ("F1", second)] {
            let mut line = label.to_owned();
            for tick in session.draft_fluid_ticks(position)? {
                line.push_str(&format!(
                    " {}/{},{},{}/{}/{}",
                    tick.fluid,
                    tick.position[0],
                    tick.position[1],
                    tick.position[2],
                    tick.delay,
                    tick.priority
                ));
            }
            actual.push(line);
        }
        session.tick = 10;
        session.game_time = 230;
        for (_, tick) in session
            .collect_generated_block_ticks()
            .context("block tick collection failed")?
        {
            let (id, position) = tick.identity();
            actual.push(format!(
                "B {}/{},{},{}",
                id, position[0], position[1], position[2]
            ));
        }
        for (_, scheduled) in session
            .collect_generated_fluid_ticks()
            .context("fluid tick collection failed")?
        {
            let tick = scheduled.key;
            let id = match (tick.kind, tick.source) {
                (native_world::fluid::FluidKind::Water, true) => "minecraft:water",
                (native_world::fluid::FluidKind::Water, false) => "minecraft:flowing_water",
                (native_world::fluid::FluidKind::Lava, true) => "minecraft:lava",
                (native_world::fluid::FluidKind::Lava, false) => "minecraft:flowing_lava",
            };
            actual.push(format!("F {}/{},{},{}", id, tick.x, tick.y, tick.z));
        }
        let source = include_str!("../tests/java/GeneratedLiveTickReplayOracle.java")
            .replace("\"minecraft:stone\"", "\"minecraft:red_sand\"");
        let java = crate::worldgen::java_worldgen_test_results(
            "GeneratedLiveTickReplayOracle",
            &source,
            &[],
        );
        assert_eq!(actual, java);
        Ok(())
    }

    #[test]
    fn generated_transfer_checks_live_saved_duplicates_and_unindexed_ticks() -> Result<()> {
        let template = super::super::tests::session();
        let home = template.player_chunk().context("missing player chunk")?;
        let at = [home.x * 16 + 1, 4, home.z * 16 + 1];
        let saved_block = SavedBlockTick {
            block: "minecraft:sand".into(),
            position: at,
            delay: 5,
            priority: 0,
        };
        let saved_fluid = SavedFluidTick {
            fluid: "minecraft:water".into(),
            position: at,
            delay: 7,
            priority: 0,
        };
        let mut world = template.world.as_ref().clone();
        world
            .saved_block_ticks
            .insert(home, vec![saved_block.clone(), saved_block]);
        world
            .saved_fluid_ticks
            .insert(home, vec![saved_fluid.clone(), saved_fluid]);
        let mut session = LoadedSession::new(
            world,
            template.origin,
            template.bounds,
            template.player.clone(),
        )
        .map_err(anyhow::Error::msg)?;
        session
            .set_initial_game_time(100)
            .map_err(anyhow::Error::msg)?;
        session.require_saved_chunk_sources()?;
        assert_eq!(session.install_saved_tick_orders(&[home])?, (true, true));
        let capture = session.capture_saved_tick_queues()?;
        let neighbor = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let mut generated = RegionTicks::new(
            BTreeMap::from([(
                home,
                converted_ticks(
                    home,
                    vec![
                        saved_tick("sand", at, 5),
                        saved_tick("sand", at, 5),
                        saved_tick("gravel", [at[0] + 1, at[1], at[2]], 3),
                    ],
                    vec![saved_tick("water", at, 7), saved_tick("water", at, 7)],
                )?,
            )]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        generated.register_chunk(neighbor, converted_ticks(neighbor, vec![], vec![])?)?;
        generated.unpack_for_transfer_test(home)?;
        let replayed = capture.replay_generated_ticks(&generated)?;
        let transfer = replayed.prepare_transfer()?;
        transfer.verify_live_sources(&replayed, &session)?;
        assert_eq!(session.sand_ticks.len(), 2);
        assert_eq!(session.fluid_ticks.len(), 2);

        let (&order, &sand) = session.sand_ticks.first_key_value().unwrap();
        session.sand_ticks.remove(&order);
        assert!(transfer.verify_live_sources(&replayed, &session).is_err());
        assert!(session.verify_saved_tick_queues(&capture).is_ok());
        session.sand_ticks.insert(order, sand);

        let (&fluid_order, &fluid) = session.fluid_ticks.first_key_value().unwrap();
        session.fluid_ticks.remove(&fluid_order);
        assert!(transfer.verify_live_sources(&replayed, &session).is_err());
        session.fluid_ticks.insert(fluid_order, fluid);
        assert!(session.fluid_pending.remove(&fluid.key));
        assert!(transfer.verify_live_sources(&replayed, &session).is_err());
        session.fluid_pending.insert(fluid.key);

        assert!(session.sand_pending.remove(&sand));
        assert!(transfer.verify_live_sources(&replayed, &session).is_err());
        session.sand_pending.insert(sand);

        let orphan = super::super::SandTickKey {
            x: neighbor.x * 16,
            y: 4,
            z: neighbor.z * 16,
            kind: crate::falling_block::FallingKind::Sand,
        };
        session.sand_pending.insert(orphan);
        assert!(transfer.verify_live_sources(&replayed, &session).is_err());
        session.sand_pending.remove(&orphan);

        let orphan_fluid = FluidTickKey {
            x: neighbor.x * 16,
            y: 4,
            z: neighbor.z * 16,
            kind: native_world::fluid::FluidKind::Water,
            source: true,
        };
        session.fluid_pending.insert(orphan_fluid);
        assert!(transfer.verify_live_sources(&replayed, &session).is_err());
        session.fluid_pending.remove(&orphan_fluid);

        let stray_order = (12, 0, 19, u64::MAX);
        session.sand_ticks.insert(stray_order, sand);
        assert!(transfer.verify_live_sources(&replayed, &session).is_err());
        session.sand_ticks.remove(&stray_order);

        let saved = Arc::make_mut(&mut session.world)
            .saved_block_ticks
            .get_mut(&home)
            .unwrap();
        saved[0].delay += 1;
        assert!(session.verify_saved_tick_queues(&capture).is_ok());
        assert!(transfer.verify_live_sources(&replayed, &session).is_err());
        Arc::make_mut(&mut session.world)
            .saved_block_ticks
            .get_mut(&home)
            .unwrap()[0]
            .delay -= 1;
        transfer.verify_live_sources(&replayed, &session)?;
        Ok(())
    }

    #[test]
    fn generated_transfer_refuses_unsupported_ticks_without_changing_replay_or_session()
    -> Result<()> {
        let (session, home, capture) = session_with_captured_ticks()?;
        for pending in [true, false] {
            let position = [home.x * 16 + 1, 4, home.z * 16 + 1];
            let saved = if pending {
                vec![saved_tick("minecraft:oak_sapling", position, 1)]
            } else {
                vec![]
            };
            let mut generated = RegionTicks::new(
                BTreeMap::from([(home, converted_ticks(home, saved, vec![])?)]),
                100,
                0,
            )?;
            generated.begin_generated_replay()?;
            if !pending {
                assert_eq!(
                    generated.schedule(TickRegistry::Block, "oak_sapling", position, 1, 0)?,
                    ScheduleOutcome::Added
                );
            }
            let replayed = capture.replay_generated_ticks(&generated)?;
            let error = replayed
                .prepare_transfer()
                .err()
                .context("unsupported tick was accepted")?;
            assert!(error.to_string().contains("unsupported"));
            assert!(replayed.is_current(&session));
            assert!(session.verify_saved_tick_queues(&capture).is_ok());
        }
        Ok(())
    }

    #[test]
    fn generated_transfer_retains_discarded_schedule_counter() -> Result<()> {
        let (mut session, home, capture) = session_with_captured_ticks()?;
        let mut generated = RegionTicks::new(
            BTreeMap::from([(home, converted_ticks(home, vec![], vec![])?)]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        assert_eq!(
            generated.schedule(
                TickRegistry::Block,
                "sand",
                [(home.x + 1) * 16, 4, home.z * 16],
                1,
                0
            )?,
            ScheduleOutcome::MissingChunk
        );
        let replayed = capture.replay_generated_ticks(&generated)?;
        let transfer = replayed.prepare_transfer()?;
        assert!(transfer.is_current(&replayed, &session));
        assert!(transfer.changes().is_empty());
        assert_eq!(transfer.next_sub_tick(), 1);
        transfer.verify_live_sources(&replayed, &session)?;
        let dirty = session.tick_dirty_chunks.clone();
        session.apply_generated_tick_transfer(&replayed, &transfer)?;
        assert_eq!(session.next_sub_tick, 1);
        assert_eq!(session.tick_dirty_chunks, dirty);
        assert!(session.sand_ticks.is_empty());
        assert!(session.fluid_ticks.is_empty());
        Ok(())
    }

    #[test]
    fn generated_transfer_rejects_unrepresentable_pending_time() -> Result<()> {
        let pos = ChunkPos { x: 0, z: 0 };
        let ticks = ChunkTicks::from_saved(pos, vec![saved_tick("minecraft:sand", [1, 2, 1], 1)])?;
        assert!(typed_generated_entries(&ticks, i64::MAX, generated_block_key).is_err());
        Ok(())
    }

    #[test]
    fn generated_transfer_rejects_changed_replay_history_without_mutating_session() -> Result<()> {
        let (session, home, capture) = session_with_captured_ticks()?;
        let mut generated = RegionTicks::new(
            BTreeMap::from([(home, converted_ticks(home, vec![], vec![])?)]),
            100,
            0,
        )?;
        generated.begin_generated_replay()?;
        let at = [home.x * 16 + 1, 4, home.z * 16 + 1];
        assert_eq!(
            generated.schedule(TickRegistry::Block, "sand", at, 1, 0)?,
            ScheduleOutcome::Added
        );
        assert_eq!(
            generated.schedule(TickRegistry::Fluid, "water", at, 2, 0)?,
            ScheduleOutcome::Added
        );
        generated.unpack_for_transfer_test(home)?;
        let original = capture.replay_generated_ticks(&generated)?;
        assert!(original.prepare_transfer().is_ok());

        let mut reordered = capture.replay_generated_ticks(&generated)?;
        Arc::make_mut(&mut reordered.history).steps.swap(1, 2);
        assert!(reordered.prepare_transfer().is_err());

        let mut late_initial = capture.replay_generated_ticks(&generated)?;
        Arc::make_mut(&mut late_initial.history).steps.swap(0, 1);
        assert!(late_initial.prepare_transfer().is_err());

        let mut omitted = capture.replay_generated_ticks(&generated)?;
        Arc::make_mut(&mut omitted.history).steps.pop();
        assert!(omitted.prepare_transfer().is_err());

        let mut incorrect_registration = capture.replay_generated_ticks(&generated)?;
        let step = &mut Arc::make_mut(&mut incorrect_registration.history).steps[0];
        let ReplayedGeneratedTickStep::InitialRegistration {
            had_live_container, ..
        } = step
        else {
            anyhow::bail!("initial registration missing");
        };
        *had_live_container = false;
        assert!(incorrect_registration.prepare_transfer().is_err());

        assert!(original.prepare_transfer().is_ok());
        assert!(session.verify_saved_tick_queues(&capture).is_ok());
        Ok(())
    }

    #[test]
    fn completing_one_saved_callback_preserves_other_unresolved_sources() {
        let mut session = super::super::tests::session();
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        session
            .unresolved_chunk_preparation
            .insert((first, Some([1; 32])), "first".into());
        session
            .unresolved_chunk_preparation
            .insert((first, Some([2; 32])), "other source".into());
        session
            .unresolved_chunk_preparation
            .insert((second, None), "unknown source".into());
        session.mark_saved_ticking_completed(
            first,
            CompletedSavedPostprocessing {
                source: [1; 32],
                dependencies: BTreeMap::from([(first, [1; 32])]),
            },
        );
        assert!(
            !session
                .unresolved_chunk_preparation
                .contains_key(&(first, Some([1; 32])))
        );
        assert!(
            session
                .unresolved_chunk_preparation
                .contains_key(&(first, Some([2; 32])))
        );
        assert!(
            session
                .unresolved_chunk_preparation
                .contains_key(&(second, None))
        );
        assert!(session.validate_saved_chunk_preparation().is_err());
        assert!(session.tick_dirty_chunks.contains(&first));
    }
}

struct BlockMove {
    old: Order,
    new: Order,
    tick: CollectedBlockTick,
}

struct FluidMove {
    old: Order,
    new: Order,
    tick: ScheduledFluid,
}

fn saved_blocks(pending: &PendingSavedTickActivation) -> Vec<SavedTick> {
    pending
        .blocks
        .iter()
        .map(|tick| SavedTick {
            kind: tick.block.clone(),
            position: tick.position,
            delay: tick.delay,
            priority: tick.priority,
        })
        .collect()
}

fn saved_fluids(pending: &PendingSavedTickActivation) -> Vec<SavedTick> {
    pending
        .fluids
        .iter()
        .map(|tick| SavedTick {
            kind: tick.fluid.clone(),
            position: tick.position,
            delay: tick.delay,
            priority: tick.priority,
        })
        .collect()
}

fn validate_index(
    order: &GeneratedTickOrder,
    pos: ChunkPos,
    saved: Vec<SavedTick>,
    now: i128,
    allow_parked: bool,
) -> Result<i64> {
    let time = i64::try_from(i128::from(order.base_time) + now)
        .context("saved tick activation time is outside the indexed clock")?;
    let expected = ChunkTicks::from_saved(pos, saved)?;
    let pending = expected
        .pending_saved()
        .context("saved ticks were activated")?;
    ensure!(
        pending
            .iter()
            .all(|tick| time.checked_add(i64::from(tick.delay)).is_some()),
        "saved tick activation would overflow the indexed clock"
    );
    let existing = order
        .queue
        .container(pos)
        .or_else(|| allow_parked.then(|| order.parked.get(&pos)).flatten())
        .context("pending saved tick container is not resident")?;
    ensure!(
        existing.pending_saved() == Some(pending),
        "pending saved tick container changed"
    );
    Ok(time)
}

fn validate_pending_tick_schedule(
    mut loaded_view: ChunkTicks,
    mut typed: Vec<ScheduledTick>,
    pos: ChunkPos,
) -> Result<()> {
    let mut indexed = Vec::new();
    while let Some(tick) = loaded_view.poll() {
        indexed.push(tick);
    }
    let compare = |a: &ScheduledTick, b: &ScheduledTick| {
        (&a.kind, a.position, a.trigger, a.priority, a.sub_tick)
            .cmp(&(&b.kind, b.position, b.trigger, b.priority, b.sub_tick))
    };
    typed.sort_unstable_by(compare);
    indexed.sort_unstable_by(compare);
    ensure!(
        typed == indexed,
        "pending tick schedule differs from the indexed queue at {pos:?}"
    );
    Ok(())
}

impl LoadedSession {
    /// Read a still-pending container at a tick boundary. The captured indexes
    /// must agree on their clock and registrations, and every original typed
    /// entry must still be present. A parked container is valid for saving.
    fn pending_save_container(
        &self,
        pos: ChunkPos,
        registry: TickRegistry,
        captured: &SavedTickQueueCapture,
    ) -> Result<(&ChunkTicks, i64)> {
        let pending = self
            .pending_saved_tick_activation
            .get(&pos)
            .context("saved chunk ticks are not pending")?;
        self.verify_saved_tick_queues(captured)?;
        self.plan_pending_saved_tick_activation_inner(pos, pending, self.scheduled_tick(), true)?;
        let order = match registry {
            TickRegistry::Block => self.generated_block_order.as_ref(),
            TickRegistry::Fluid => self.generated_fluid_order.as_ref(),
        }
        .context("pending saved tick index is unavailable")?;
        let resident = order.queue.container(pos);
        let parked = order.parked.get(&pos);
        ensure!(
            resident.is_some() != parked.is_some(),
            "pending saved tick container is missing or duplicated at {pos:?}"
        );
        let registered_time = i64::try_from(i128::from(order.base_time) + pending.registered_at)
            .context("pending saved tick registration time is outside the indexed clock")?;
        Ok((
            resident.or(parked).expect("validated container"),
            registered_time,
        ))
    }

    /// The typed queues represent original ticks as if unpacked on load. Check
    /// them against that view first, then write Java's actual pending-first
    /// representation, whose original delays have not elapsed.
    pub(super) fn pack_pending_saved_block_ticks(
        &self,
        pos: ChunkPos,
        typed: Vec<SavedBlockTick>,
        subticks: Vec<i64>,
        captured: &SavedTickQueueCapture,
    ) -> Result<Vec<SavedBlockTick>> {
        let (container, registered_time) =
            self.pending_save_container(pos, TickRegistry::Block, captured)?;
        ensure!(
            typed.len() == subticks.len(),
            "block tick order is incomplete"
        );
        let scheduled = typed
            .iter()
            .zip(subticks)
            .map(|(tick, sub_tick)| ScheduledTick {
                kind: tick.block.clone(),
                position: tick.position,
                trigger: self.game_time.wrapping_add(i64::from(tick.delay)),
                priority: tick.priority,
                sub_tick,
            })
            .collect();
        let convert = |ticks: Vec<SavedTick>| {
            ticks
                .into_iter()
                .map(|tick| SavedBlockTick {
                    block: tick.kind,
                    position: tick.position,
                    delay: tick.delay,
                    priority: tick.priority,
                })
                .collect::<Vec<_>>()
        };
        let mut loaded_view = container.clone();
        loaded_view.unpack(registered_time);
        ensure!(
            convert(loaded_view.pack(self.game_time)) == typed,
            "pending block tick index differs from the typed queue at {pos:?}"
        );
        validate_pending_tick_schedule(loaded_view, scheduled, pos)?;
        Ok(convert(container.pack(self.game_time)))
    }

    pub(super) fn pack_pending_saved_fluid_ticks(
        &self,
        pos: ChunkPos,
        typed: Vec<SavedFluidTick>,
        subticks: Vec<i64>,
        captured: &SavedTickQueueCapture,
    ) -> Result<Vec<SavedFluidTick>> {
        let (container, registered_time) =
            self.pending_save_container(pos, TickRegistry::Fluid, captured)?;
        ensure!(
            typed.len() == subticks.len(),
            "fluid tick order is incomplete"
        );
        let scheduled = typed
            .iter()
            .zip(subticks)
            .map(|(tick, sub_tick)| ScheduledTick {
                kind: tick.fluid.clone(),
                position: tick.position,
                trigger: self.game_time.wrapping_add(i64::from(tick.delay)),
                priority: tick.priority,
                sub_tick,
            })
            .collect();
        let convert = |ticks: Vec<SavedTick>| {
            ticks
                .into_iter()
                .map(|tick| SavedFluidTick {
                    fluid: tick.kind,
                    position: tick.position,
                    delay: tick.delay,
                    priority: tick.priority,
                })
                .collect::<Vec<_>>()
        };
        let mut loaded_view = container.clone();
        loaded_view.unpack(registered_time);
        ensure!(
            convert(loaded_view.pack(self.game_time)) == typed,
            "pending fluid tick index differs from the typed queue at {pos:?}"
        );
        validate_pending_tick_schedule(loaded_view, scheduled, pos)?;
        Ok(convert(container.pack(self.game_time)))
    }

    /// Confirm that an unstarted holder has exactly its original tick data.
    /// Unlike activation, preservation also permits a parked container.
    pub(super) fn validate_unstarted_saved_ticks(&self, pos: ChunkPos) -> Result<()> {
        let pending = self
            .pending_saved_tick_activation
            .get(&pos)
            .context("saved chunk ticks are not pending")?;
        self.plan_pending_saved_tick_activation_inner(pos, pending, self.scheduled_tick(), true)?;
        match (&self.generated_block_order, &self.generated_fluid_order) {
            (None, None) => {}
            (Some(blocks), Some(fluids)) => {
                for (order, saved) in [
                    (blocks, saved_blocks(pending)),
                    (fluids, saved_fluids(pending)),
                ] {
                    let resident = order.queue.container(pos);
                    let parked = order.parked.get(&pos);
                    ensure!(
                        resident.is_some() != parked.is_some(),
                        "pending saved tick container is missing or duplicated"
                    );
                    let current = resident.or(parked).expect("validated container");
                    ensure!(
                        *current == ChunkTicks::from_saved(pos, saved)?,
                        "pending saved tick container has changed"
                    );
                }
            }
            _ => anyhow::bail!("saved block and fluid tick indexes are inconsistent"),
        }
        Ok(())
    }

    /// Check every original entry and both indexes before changing any queue.
    fn plan_pending_saved_tick_activation(
        &self,
        pos: ChunkPos,
        pending: &PendingSavedTickActivation,
        now: i128,
    ) -> Result<(Vec<BlockMove>, Vec<FluidMove>, Option<i64>, Option<i64>)> {
        self.plan_pending_saved_tick_activation_inner(pos, pending, now, false)
    }

    fn plan_pending_saved_tick_activation_inner(
        &self,
        pos: ChunkPos,
        pending: &PendingSavedTickActivation,
        now: i128,
        allow_parked: bool,
    ) -> Result<(Vec<BlockMove>, Vec<FluidMove>, Option<i64>, Option<i64>)> {
        ensure!(
            now >= pending.registered_at,
            "saved tick clock moved backwards"
        );
        ensure!(
            self.world
                .saved_block_ticks
                .get(&pos)
                .map_or(&[][..], Vec::as_slice)
                == pending.source_blocks()
                && self
                    .world
                    .saved_fluid_ticks
                    .get(&pos)
                    .map_or(&[][..], Vec::as_slice)
                    == pending.source_fluids(),
            "pending saved tick source changed"
        );
        let blocks = ChunkTicks::from_saved(pos, saved_blocks(pending))?;
        let fluids = ChunkTicks::from_saved(pos, saved_fluids(pending))?;
        let block_time = self
            .generated_block_order
            .as_ref()
            .map(|order| validate_index(order, pos, saved_blocks(pending), now, allow_parked))
            .transpose()?;
        let fluid_time = self
            .generated_fluid_order
            .as_ref()
            .map(|order| validate_index(order, pos, saved_fluids(pending), now, allow_parked))
            .transpose()?;
        let block_entries = blocks
            .pending_saved()
            .context("missing saved block ticks")?;
        let fluid_entries = fluids
            .pending_saved()
            .context("missing saved fluid ticks")?;
        let mut block_moves = Vec::with_capacity(block_entries.len());
        for (index, tick) in block_entries.iter().enumerate() {
            let subtick = index as i64 - block_entries.len() as i64;
            let due = pending.registered_at + i128::from(tick.delay);
            let start = (due, tick.priority, subtick, 0);
            let end = (due, tick.priority, subtick, u64::MAX);
            let entry = generated_block_key(&ScheduledTick {
                kind: tick.kind.clone(),
                position: tick.position,
                trigger: 0,
                priority: tick.priority,
                sub_tick: subtick,
            })
            .context("unsupported pending saved block tick")?;
            macro_rules! find {
                ($queue:expr, $make:expr) => {
                    $queue.range(start..=end).find_map(|(order, &key)| {
                        let actual: CollectedBlockTick = $make(key);
                        (actual == entry).then_some(*order)
                    })
                };
            }
            let old = match entry {
                CollectedBlockTick::Inert(_) => {
                    find!(self.inert_block_ticks, CollectedBlockTick::Inert)
                }
                CollectedBlockTick::Sand(_) => find!(self.sand_ticks, CollectedBlockTick::Sand),
                CollectedBlockTick::Button(_) => {
                    find!(self.button_ticks, CollectedBlockTick::Button)
                }
                CollectedBlockTick::Soil(..) => {
                    find!(self.soil_ticks, |(p, kind)| CollectedBlockTick::Soil(
                        p, kind
                    ))
                }
                CollectedBlockTick::Lamp(_) => find!(self.lamp_ticks, CollectedBlockTick::Lamp),
                CollectedBlockTick::Ice(_) => find!(self.ice_ticks, CollectedBlockTick::Ice),
                CollectedBlockTick::Bubble(_) => {
                    find!(self.bubble_ticks, CollectedBlockTick::Bubble)
                }
                CollectedBlockTick::Sensor(_) => {
                    find!(self.sensor_ticks, CollectedBlockTick::Sensor)
                }
                CollectedBlockTick::Leaf(_) => find!(self.leaf_ticks, CollectedBlockTick::Leaf),
                CollectedBlockTick::Speleothem(_) => {
                    find!(self.speleothem_ticks, CollectedBlockTick::Speleothem)
                }
            }
            .context("pending saved block tick changed")?;
            let new = (now + i128::from(tick.delay), old.1, old.2, old.3);
            macro_rules! vacant {
                ($queue:expr) => {
                    old == new || !$queue.contains_key(&new)
                };
            }
            ensure!(
                match entry {
                    CollectedBlockTick::Inert(_) => vacant!(self.inert_block_ticks),
                    CollectedBlockTick::Sand(_) => vacant!(self.sand_ticks),
                    CollectedBlockTick::Button(_) => vacant!(self.button_ticks),
                    CollectedBlockTick::Soil(..) => vacant!(self.soil_ticks),
                    CollectedBlockTick::Lamp(_) => vacant!(self.lamp_ticks),
                    CollectedBlockTick::Ice(_) => vacant!(self.ice_ticks),
                    CollectedBlockTick::Bubble(_) => vacant!(self.bubble_ticks),
                    CollectedBlockTick::Sensor(_) => vacant!(self.sensor_ticks),
                    CollectedBlockTick::Leaf(_) => vacant!(self.leaf_ticks),
                    CollectedBlockTick::Speleothem(_) => vacant!(self.speleothem_ticks),
                },
                "pending saved block tick would overwrite another schedule"
            );
            block_moves.push(BlockMove {
                old,
                new,
                tick: entry,
            });
        }
        let mut fluid_moves = Vec::with_capacity(fluid_entries.len());
        for (index, tick) in fluid_entries.iter().enumerate() {
            let subtick = index as i64 - fluid_entries.len() as i64;
            let due = pending.registered_at + i128::from(tick.delay);
            let start = (due, tick.priority, subtick, 0);
            let end = (due, tick.priority, subtick, u64::MAX);
            let key = generated_fluid_key(&ScheduledTick {
                kind: tick.kind.clone(),
                position: tick.position,
                trigger: 0,
                priority: tick.priority,
                sub_tick: subtick,
            })
            .context("unsupported pending saved fluid tick")?;
            let (&old, &scheduled) = self
                .fluid_ticks
                .range(start..=end)
                .find(|(_, scheduled)| scheduled.key == key)
                .context("pending saved fluid tick changed")?;
            let new = (now + i128::from(tick.delay), old.1, old.2, old.3);
            ensure!(
                old == new || !self.fluid_ticks.contains_key(&new),
                "pending saved fluid tick would overwrite another schedule"
            );
            fluid_moves.push(FluidMove {
                old,
                new,
                tick: scheduled,
            });
        }
        Ok((block_moves, fluid_moves, block_time, fluid_time))
    }

    pub(super) fn activate_pending_saved_ticks(&mut self, pos: ChunkPos) -> Result<()> {
        self.activate_pending_saved_ticks_inner(pos, true)
    }

    fn activate_pending_saved_ticks_inner(
        &mut self,
        pos: ChunkPos,
        unpack_indexes: bool,
    ) -> Result<()> {
        let Some(pending) = self.pending_saved_tick_activation.get(&pos) else {
            return Ok(());
        };
        let now = self.scheduled_tick();
        let (blocks, fluids, block_time, fluid_time) =
            self.plan_pending_saved_tick_activation(pos, pending, now)?;
        for change in blocks {
            macro_rules! move_tick {
                ($queue:expr) => {{
                    let tick = $queue.remove(&change.old).expect("validated saved tick");
                    let previous = $queue.insert(change.new, tick);
                    debug_assert!(previous.is_none());
                }};
            }
            match change.tick {
                CollectedBlockTick::Inert(_) => move_tick!(self.inert_block_ticks),
                CollectedBlockTick::Sand(_) => move_tick!(self.sand_ticks),
                CollectedBlockTick::Button(_) => move_tick!(self.button_ticks),
                CollectedBlockTick::Soil(..) => move_tick!(self.soil_ticks),
                CollectedBlockTick::Lamp(_) => move_tick!(self.lamp_ticks),
                CollectedBlockTick::Ice(_) => move_tick!(self.ice_ticks),
                CollectedBlockTick::Bubble(_) => move_tick!(self.bubble_ticks),
                CollectedBlockTick::Sensor(_) => move_tick!(self.sensor_ticks),
                CollectedBlockTick::Leaf(_) => move_tick!(self.leaf_ticks),
                CollectedBlockTick::Speleothem(_) => move_tick!(self.speleothem_ticks),
            }
        }
        for change in fluids {
            let tick = self
                .fluid_ticks
                .remove(&change.old)
                .expect("validated saved fluid tick");
            debug_assert_eq!(tick.key, change.tick.key);
            let previous = self.fluid_ticks.insert(change.new, tick);
            debug_assert!(previous.is_none());
        }
        if let Some(time) = block_time.filter(|_| unpack_indexes) {
            Arc::make_mut(
                &mut self
                    .generated_block_order
                    .as_mut()
                    .expect("validated saved block index")
                    .queue,
            )
            .unpack_container(pos, time)
            .expect("validated saved block container");
        }
        if let Some(time) = fluid_time.filter(|_| unpack_indexes) {
            Arc::make_mut(
                &mut self
                    .generated_fluid_order
                    .as_mut()
                    .expect("validated saved fluid index")
                    .queue,
            )
            .unpack_container(pos, time)
            .expect("validated saved fluid container");
        }
        self.pending_saved_tick_activation.remove(&pos);
        self.random_tick_revision = None;
        Ok(())
    }
}
