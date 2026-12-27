//! The section-light part of Java's threaded light-task executor.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use crate::{
    block_light::LightBounds,
    loaded::{ChunkPos, LIGHT_BYTES, World},
};

use super::{
    DisabledLightChannels, LightChannel, QueuedLightEvent, QueuedSectionLightTracker,
    StoredLightLayer, VisibleLightSnapshot, WorldLightPatch,
};

/// `ThreadedLevelLightEngine` runs an update as soon as this many tasks arrive.
pub const THREADED_LIGHT_BATCH_SIZE: usize = 1_000;

/// A deferred light input belongs to one producer, even if another producer
/// independently uses the same sequence number.
#[derive(Clone, Debug)]
pub struct DeferredLightId {
    owner: Arc<()>,
    sequence: u64,
}

impl DeferredLightId {
    pub fn new(owner: Arc<()>, sequence: u64) -> Self {
        Self { owner, sequence }
    }

    pub fn belongs_to(&self, owner: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.owner, owner)
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }
}

impl PartialEq for DeferredLightId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner) && self.sequence == other.sequence
    }
}

impl Eq for DeferredLightId {}

/// The current chunk inputs needed by an initialization post-update task.
pub struct DeferredLightInitialization {
    pub position: ChunkPos,
    pub is_lighted: bool,
    pub highest_source_y: Option<i32>,
}

/// The block revision and initialized sky-source heights observed during a
/// light update. All affected chunks and prior light tasks must belong to the
/// same engine history, and inputs must remain stable throughout that update.
pub struct LightCheckInputs<'a> {
    pub world: &'a World,
    pub bounds: LightBounds,
    pub sky_sources: &'a BTreeMap<ChunkPos, Arc<[i32; 256]>>,
}

/// One task already delivered by the chunk task dispatcher, in its actual
/// execution order. A pre-update task may contain several section operations
/// because Java's initialization runnable registers all of its sections.
#[derive(Clone, Eq, PartialEq)]
pub enum LightQueueTask {
    /// One section operation delivered as one pre-update task.
    PreEvent(QueuedLightEvent),
    /// Several section operations performed by one pre-update task.
    PreUpdate(Vec<QueuedLightEvent>),
    /// Resolve a chunk's current section statuses when the pre-update runs.
    PreInitialize { request: DeferredLightId },
    /// Queue a block check for the shared light update. Repeated positions are
    /// retained here and coalesced in Java's pending-node order at the drain.
    PreCheckBlock { position: [i32; 3] },
    /// Enqueue the block and sky sources for this chunk at this pre-update
    /// position; their propagation runs with the other work in this batch.
    PrePropagateSources { position: ChunkPos },
    /// Resolve `lightChunk`'s captured is-lighted decision at its actual
    /// pre-update. An already-lit chunk enqueues no source propagation.
    PreLightChunk { request: DeferredLightId },
    /// The initialization callback sets source enablement from the chunk's
    /// saved-light status, releases retained data, and completes its future.
    PostInitialize {
        position: ChunkPos,
        is_lighted: bool,
        highest_source_y: Option<i32>,
        completion: u64,
    },
    /// Resolve enablement at the post-update callback, then finish the request.
    PostInitializeDeferred { request: DeferredLightId },
    /// Mark a chunk's light correct and finish its `LIGHT` future at the
    /// actual post-update callback. Its pre task may arrive in another update.
    PostLightChunk { request: DeferredLightId },
    /// A post-update completion with no section-storage changes.
    PostNotify { completion: u64 },
}

/// Supplies live inputs only at the phase where Java reads them. Callbacks
/// must not reenter the queue. A failed callback poisons the whole executor.
pub trait LightQueueHooks {
    /// Observe the arrays published by the shared update before any post task
    /// completes a chunk. A failure poisons the executor like other hooks.
    fn published(&mut self, _view: LightQueueView<'_>) -> Option<()> {
        Some(())
    }

    fn initialize_sections(&mut self, _request: &DeferredLightId) -> Option<Vec<QueuedLightEvent>> {
        None
    }

    fn initialization(
        &mut self,
        _request: &DeferredLightId,
    ) -> Option<DeferredLightInitialization> {
        None
    }

    fn initialized(&mut self, _request: &DeferredLightId, _view: LightQueueView<'_>) -> Option<()> {
        None
    }

    /// Resolve the `lightChunk` decision captured before the chunk was marked
    /// incorrect. `Some(None)` skips propagation; `None` rejects the request.
    fn light_chunk(&mut self, _request: &DeferredLightId) -> Option<Option<ChunkPos>> {
        None
    }

    /// Publish the chunk's completed state and future after this update.
    fn light_chunk_completed(
        &mut self,
        _request: &DeferredLightId,
        _view: LightQueueView<'_>,
    ) -> Option<()> {
        None
    }

    /// Resolve the final world only after all pre-update tasks have run. The
    /// positions are in delivery order, including duplicate checks.
    fn block_checks(&mut self, _positions: &[[i32; 3]]) -> Option<LightCheckInputs<'_>> {
        None
    }

    /// Resolve one stable revision for all source tasks and block checks in
    /// the update. Positions preserve delivery order and include duplicates.
    fn source_propagations(
        &mut self,
        _chunks: &[ChunkPos],
        _checks: &[[i32; 3]],
    ) -> Option<LightCheckInputs<'_>> {
        None
    }

    fn completed(&mut self, completion: u64, view: LightQueueView<'_>) -> Option<()>;
}

struct ExternalCallbacks<'a, F>(&'a mut F);

impl<F> LightQueueHooks for ExternalCallbacks<'_, F>
where
    F: for<'a> FnMut(u64, LightQueueView<'a>) -> Option<()>,
{
    fn completed(&mut self, completion: u64, view: LightQueueView<'_>) -> Option<()> {
        (self.0)(completion, view)
    }
}

/// Published storage available to a post-update callback. The internal
/// updating map is deliberately not exposed: post-update source changes are
/// not published until a later light update.
#[derive(Clone, Copy)]
pub struct LightQueueView<'a> {
    tracker: &'a QueuedSectionLightTracker,
}

impl LightQueueView<'_> {
    #[cfg(test)]
    pub(super) fn tracker(&self) -> &QueuedSectionLightTracker {
        self.tracker
    }

    pub fn snapshot(&self) -> &VisibleLightSnapshot {
        self.tracker.snapshot()
    }

    pub fn visible_layer(
        &self,
        channel: LightChannel,
        position: ChunkPos,
        section_y: i32,
    ) -> Option<Option<StoredLightLayer>> {
        self.tracker.visible_layer(channel, position, section_y)
    }

    pub fn data_layer(
        &self,
        channel: LightChannel,
        position: ChunkPos,
        section_y: i32,
    ) -> Option<Option<StoredLightLayer>> {
        self.tracker.data_layer(channel, position, section_y)
    }
}

/// A published light view captured from one executor revision. Pending tasks
/// and deferred post-update changes are not included in the visible arrays.
/// The caller must still establish that the executor observed the whole light
/// history and that its inputs belong to the same world.
#[derive(Clone)]
pub struct CapturedLightRevision {
    owner: Arc<()>,
    revision: u64,
    visible: VisibleLightSnapshot,
}

/// A world patch bound to the executor revision from which it was prepared.
/// Applying it still requires the caller to validate world source and epoch.
pub struct PreparedLightWorldPatch {
    owner: Arc<()>,
    revision: u64,
    patch: WorldLightPatch,
}

/// One section's raw saved layers. An omitted layer is distinct from an
/// explicitly byte-backed, all-zero layer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedChunkLightSection {
    pub y: i8,
    pub block: Option<Arc<[u8; LIGHT_BYTES]>>,
    pub sky: Option<Arc<[u8; LIGHT_BYTES]>>,
}

/// Raw layers copied at one executor revision in Java's light-section order.
/// This does not assert that the chunk's light stage or task history is
/// complete, nor does it authorize saving the world.
#[derive(Clone)]
pub struct CapturedChunkLight {
    owner: Arc<()>,
    revision: u64,
    position: ChunkPos,
    bounds: LightBounds,
    sections: Vec<SavedChunkLightSection>,
}

impl CapturedChunkLight {
    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn bounds(&self) -> LightBounds {
        self.bounds
    }

    /// Includes both padding sections even when neither contains saved light.
    pub fn sections(&self) -> &[SavedChunkLightSection] {
        &self.sections
    }
}

impl CapturedLightRevision {
    pub fn snapshot(&self) -> &VisibleLightSnapshot {
        &self.visible
    }

    /// Prepare away from the engine. The previous view, if supplied, must be
    /// the exact light/world pair last published together, as required by
    /// `WorldLightPatch::prepare`.
    pub fn prepare_world_patch(
        &self,
        world: &World,
        previous: Option<(
            &World,
            &VisibleLightSnapshot,
            LightBounds,
            DisabledLightChannels,
        )>,
        bounds: LightBounds,
        disabled: DisabledLightChannels,
    ) -> Option<PreparedLightWorldPatch> {
        Some(PreparedLightWorldPatch {
            owner: Arc::clone(&self.owner),
            revision: self.revision,
            patch: WorldLightPatch::prepare(world, previous, &self.visible, bounds, disabled)?,
        })
    }
}

/// Replays the section-storage tasks of one consecutive light executor.
/// The caller supplies the dispatch order and every update boundary; this does
/// not infer task priority, block edits, source tasks, or live-world history.
/// Post-initialization source heights must match the actual callback time.
pub struct ThreadedSectionLightQueue {
    identity: Arc<()>,
    revision: u64,
    tracker: QueuedSectionLightTracker,
    tasks: VecDeque<LightQueueTask>,
    post_changes: Vec<QueuedLightEvent>,
    failed: bool,
}

impl ThreadedSectionLightQueue {
    pub fn new(tracker: QueuedSectionLightTracker) -> Self {
        Self {
            identity: Arc::new(()),
            revision: 0,
            tracker,
            tasks: VecDeque::new(),
            post_changes: Vec::new(),
            failed: false,
        }
    }

    /// Published layers are unavailable after a failed or panicking update.
    pub fn view(&self) -> Option<LightQueueView<'_>> {
        (!self.failed).then_some(LightQueueView {
            tracker: &self.tracker,
        })
    }

    /// Share the currently published arrays with a background preparer.
    /// Capturing does not assert that pending tasks have already run.
    pub fn capture(&self) -> Option<CapturedLightRevision> {
        let view = self.view()?;
        Some(CapturedLightRevision {
            owner: Arc::clone(&self.identity),
            revision: self.revision,
            visible: view.snapshot().clone(),
        })
    }

    /// Capture only requested complete columns; an unknown column rejects the
    /// capture instead of being treated as empty. Layer bytes remain shared.
    pub fn capture_columns(
        &self,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Option<CapturedLightRevision> {
        let view = self.view()?;
        let snapshot = view.snapshot();
        let mut visible =
            VisibleLightSnapshot::new(snapshot.has_block_channel(), snapshot.has_sky_channel());
        for position in positions {
            visible.insert_complete_column(position, snapshot.complete_column(position)?);
        }
        Some(CapturedLightRevision {
            owner: Arc::clone(&self.identity),
            revision: self.revision,
            visible,
        })
    }

    /// Copy the raw layers `SerializableChunkData.copyOf` would observe. The
    /// queued layer takes precedence over visible storage. Java checks
    /// `isEmpty` and copies each selected `DataLayer`; the later `getData`
    /// materializes that copy, not the engine's original layer. Shared,
    /// immutable byte arrays give this snapshot the same isolation.
    ///
    /// Pending tasks and post-update changes remain unprocessed. The caller
    /// must separately establish their actual execution order, a matching
    /// world source, and light-stage completion before using this for saving.
    pub fn capture_chunk_light_for_save(
        &self,
        position: ChunkPos,
        bounds: LightBounds,
    ) -> Option<CapturedChunkLight> {
        let view = self.view()?;
        let mut sections = Vec::new();
        for block_y in bounds.light_range().step_by(16) {
            let section_y = block_y.div_euclid(16);
            let layer = |channel| {
                Some(
                    view.data_layer(channel, position, section_y)?
                        .filter(|layer| !layer.is_empty())
                        .map(|layer| Arc::clone(layer.bytes())),
                )
            };
            sections.push(SavedChunkLightSection {
                y: i8::try_from(section_y).ok()?,
                block: layer(LightChannel::Block)?,
                sky: layer(LightChannel::Sky)?,
            });
        }
        Some(CapturedChunkLight {
            owner: Arc::clone(&self.identity),
            revision: self.revision,
            position,
            bounds,
            sections,
        })
    }

    /// The immutable borrow prevents engine changes while the caller consumes
    /// the capture. World identity, epoch, and complete history remain the
    /// caller's responsibility.
    pub fn chunk_light_capture_is_current(&self, capture: &CapturedChunkLight) -> bool {
        !self.failed
            && Arc::ptr_eq(&self.identity, &capture.owner)
            && self.revision == capture.revision
    }

    /// Commit only against the same unmodified executor and unchanged covered
    /// world chunks. The immutable borrow prevents another engine update
    /// between the revision check and the patch application. Saved-world
    /// epochs, source identities and complete event history remain the
    /// caller's responsibility.
    pub fn apply_world_patch(
        &self,
        prepared: PreparedLightWorldPatch,
        world: &mut World,
    ) -> Option<BTreeSet<ChunkPos>> {
        if self.failed
            || !Arc::ptr_eq(&self.identity, &prepared.owner)
            || self.revision != prepared.revision
        {
            return None;
        }
        prepared.patch.apply(world)
    }

    fn begin_mutation(&mut self) -> Option<()> {
        if self.failed {
            return None;
        }
        let Some(revision) = self.revision.checked_add(1) else {
            self.failed = true;
            return None;
        };
        self.revision = revision;
        Some(())
    }

    pub fn pending_tasks(&self) -> usize {
        self.tasks.len()
    }

    /// Post-update changes have executed logically but still need a later
    /// update before their light arrays are published.
    pub fn has_deferred_changes(&self) -> bool {
        !self.post_changes.is_empty()
    }

    /// A new session may bind a reader only before this engine has received
    /// any section, saved-light, or source-enablement history.
    pub fn is_fresh(&self) -> bool {
        !self.failed
            && self.tasks.is_empty()
            && self.post_changes.is_empty()
            && self.tracker.data_sections().is_empty()
            && self.tracker.active_chunks().is_empty()
            && self.tracker.saved_history_chunks().next().is_none()
    }

    /// Extend coverage only for an engine whose earlier events were all
    /// observed. This does not register sections or invent any saved data.
    pub fn cover_chunk_halo(&mut self, position: ChunkPos) -> Option<()> {
        self.begin_mutation()?;
        self.tracker.cover_chunk_halo(position)
    }

    /// Deliver a task to the consecutive executor. The 1,000th task runs an
    /// update immediately, as Java does. A failed update poisons this queue;
    /// neither it nor its tracker may then be published.
    pub fn submit<F>(&mut self, task: LightQueueTask, complete: &mut F) -> Option<()>
    where
        F: for<'a> FnMut(u64, LightQueueView<'a>) -> Option<()>,
    {
        self.submit_with_hooks(task, &mut ExternalCallbacks(complete))
    }

    /// A 1,000-task automatic update uses these same hooks immediately.
    pub fn submit_with_hooks<H: LightQueueHooks + ?Sized>(
        &mut self,
        task: LightQueueTask,
        hooks: &mut H,
    ) -> Option<()> {
        self.begin_mutation()?;
        self.tasks.push_back(task);
        if self.tasks.len() == THREADED_LIGHT_BATCH_SIZE {
            self.run_update_with_hooks(hooks)?;
        }
        Some(())
    }

    /// Run all pre-update tasks in delivery order, drain once, then run the
    /// post-update callbacks in delivery order. Completion is invoked in the
    /// post phase, before another update can publish their source changes.
    ///
    /// The callback must not reenter this executor. If it returns `None` or
    /// panics, or an input cannot be represented, the queue remains poisoned
    /// rather than exposing a partial engine as a completed result.
    pub fn run_update<F>(&mut self, complete: &mut F) -> Option<usize>
    where
        F: for<'a> FnMut(u64, LightQueueView<'a>) -> Option<()>,
    {
        self.run_update_with_hooks(&mut ExternalCallbacks(complete))
    }

    pub fn run_update_with_hooks<H: LightQueueHooks + ?Sized>(
        &mut self,
        hooks: &mut H,
    ) -> Option<usize> {
        self.begin_mutation()?;
        self.failed = true;
        let count = self.tasks.len().min(THREADED_LIGHT_BATCH_SIZE);
        let mut before = self.post_changes.clone();
        let mut checks = Vec::new();
        let mut propagations = Vec::new();
        for task in self.tasks.iter().take(count) {
            match task {
                LightQueueTask::PreEvent(event) => before.push(event.clone()),
                LightQueueTask::PreUpdate(events) => before.extend(events.iter().cloned()),
                LightQueueTask::PreInitialize { request } => {
                    before.extend(hooks.initialize_sections(request)?);
                }
                LightQueueTask::PreCheckBlock { position } => checks.push(*position),
                LightQueueTask::PrePropagateSources { position } => {
                    propagations.push((before.len(), *position));
                }
                LightQueueTask::PreLightChunk { request } => {
                    if let Some(position) = hooks.light_chunk(request)? {
                        propagations.push((before.len(), position));
                    }
                }
                LightQueueTask::PostInitialize { .. }
                | LightQueueTask::PostInitializeDeferred { .. }
                | LightQueueTask::PostLightChunk { .. }
                | LightQueueTask::PostNotify { .. } => {}
            }
        }

        // The queue owns its tracker. A failure poisons the queue and prevents
        // access to the partial state, so the update needs no full map clone.
        if !propagations.is_empty() {
            let chunks: Vec<_> = propagations.iter().map(|(_, position)| *position).collect();
            let input = hooks.source_propagations(&chunks, &checks)?;
            self.tracker.apply_mixed_in_place(
                input.world,
                input.bounds,
                &before,
                &checks,
                &propagations,
                input.sky_sources,
            )?;
        } else if checks.is_empty() {
            self.tracker.apply_drain_in_place(&before)?;
        } else {
            let input = hooks.block_checks(&checks)?;
            self.tracker.apply_changes_in_place(
                input.world,
                input.bounds,
                &before,
                &checks,
                input.sky_sources,
            )?;
        }
        for task in self.tasks.iter().take(count) {
            if let LightQueueTask::PostInitialize {
                position,
                is_lighted,
                highest_source_y,
                ..
            } = task
            {
                self.tracker.validate_post_initialization(
                    *position,
                    *is_lighted,
                    *highest_source_y,
                )?;
            }
        }
        hooks.published(LightQueueView {
            tracker: &self.tracker,
        })?;
        self.post_changes.clear();
        for _ in 0..count {
            match self.tasks.pop_front()? {
                LightQueueTask::PreEvent(_)
                | LightQueueTask::PreUpdate(_)
                | LightQueueTask::PreInitialize { .. }
                | LightQueueTask::PreCheckBlock { .. }
                | LightQueueTask::PrePropagateSources { .. }
                | LightQueueTask::PreLightChunk { .. } => {}
                LightQueueTask::PostInitialize {
                    position,
                    is_lighted,
                    highest_source_y,
                    completion,
                } => {
                    append_initialization(
                        &mut self.post_changes,
                        position,
                        is_lighted,
                        highest_source_y,
                    );
                    hooks.completed(
                        completion,
                        LightQueueView {
                            tracker: &self.tracker,
                        },
                    )?;
                }
                LightQueueTask::PostInitializeDeferred { request } => {
                    let input = hooks.initialization(&request)?;
                    self.tracker.validate_post_initialization(
                        input.position,
                        input.is_lighted,
                        input.highest_source_y,
                    )?;
                    append_initialization(
                        &mut self.post_changes,
                        input.position,
                        input.is_lighted,
                        input.highest_source_y,
                    );
                    hooks.initialized(
                        &request,
                        LightQueueView {
                            tracker: &self.tracker,
                        },
                    )?;
                }
                LightQueueTask::PostLightChunk { request } => hooks.light_chunk_completed(
                    &request,
                    LightQueueView {
                        tracker: &self.tracker,
                    },
                )?,
                LightQueueTask::PostNotify { completion } => hooks.completed(
                    completion,
                    LightQueueView {
                        tracker: &self.tracker,
                    },
                )?,
            }
        }
        self.failed = false;
        Some(count)
    }

    /// Return the underlying tracker only after all tasks and post-update
    /// changes have reached a later completed light update.
    pub fn try_into_tracker(self) -> Result<QueuedSectionLightTracker, Self> {
        if self.failed || !self.tasks.is_empty() || !self.post_changes.is_empty() {
            Err(self)
        } else {
            Ok(self.tracker)
        }
    }
}

fn append_initialization(
    events: &mut Vec<QueuedLightEvent>,
    position: ChunkPos,
    is_lighted: bool,
    highest_source_y: Option<i32>,
) {
    events.push(QueuedLightEvent::Enable {
        position,
        enabled: is_lighted,
        highest_source_y,
    });
    events.push(QueuedLightEvent::Retain {
        position,
        retain: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> ThreadedSectionLightQueue {
        let tracker = QueuedSectionLightTracker::fresh(
            true,
            true,
            (-1..=1).flat_map(|x| (-1..=1).map(move |z| ChunkPos { x, z })),
        )
        .unwrap();
        ThreadedSectionLightQueue::new(tracker)
    }

    #[test]
    fn publication_runs_after_the_update_and_before_post_callbacks() {
        struct Hooks {
            calls: Vec<&'static str>,
            reject: bool,
        }
        impl LightQueueHooks for Hooks {
            fn published(&mut self, view: LightQueueView<'_>) -> Option<()> {
                self.calls.push("published");
                view.visible_layer(LightChannel::Block, ChunkPos { x: 0, z: 0 }, 0)??;
                (!self.reject).then_some(())
            }

            fn completed(&mut self, _: u64, _: LightQueueView<'_>) -> Option<()> {
                self.calls.push("post");
                Some(())
            }
        }
        for reject in [false, true] {
            let mut queue = fresh();
            let mut hooks = Hooks {
                calls: Vec::new(),
                reject,
            };
            queue
                .submit_with_hooks(
                    LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                        position: ChunkPos { x: 0, z: 0 },
                        section_y: 0,
                        nonempty: true,
                    }),
                    &mut hooks,
                )
                .unwrap();
            queue
                .submit_with_hooks(LightQueueTask::PostNotify { completion: 1 }, &mut hooks)
                .unwrap();
            let result = queue.run_update_with_hooks(&mut hooks);
            if reject {
                assert_eq!(result, None);
                assert_eq!(hooks.calls, ["published"]);
                assert!(queue.view().is_none());
            } else {
                assert_eq!(result, Some(2));
                assert_eq!(hooks.calls, ["published", "post"]);
                assert!(queue.view().is_some());
            }
        }
    }

    fn patch_world() -> (World, ChunkPos, LightBounds) {
        use crate::loaded::Chunk;

        let position = ChunkPos { x: 0, z: 0 };
        let mut world = World::new("minecraft:overworld");
        world.chunks.insert(
            position,
            Arc::new(Chunk {
                position,
                status: Some("minecraft:full".into()),
                block_light_correct: false,
                sections: BTreeMap::new(),
            }),
        );
        (world, position, LightBounds::new(0, 16).unwrap())
    }

    #[test]
    fn captured_world_patch_checks_engine_and_world_before_publication() {
        let queue = fresh();
        let other = fresh();
        let (mut world, position, bounds) = patch_world();
        let capture = queue.capture_columns([position]).unwrap();
        assert!(queue.capture_columns([ChunkPos { x: 4, z: 4 }]).is_none());
        assert_eq!(capture.snapshot().covered_chunks().count(), 1);
        assert_eq!(
            queue.capture().unwrap().snapshot().covered_chunks().count(),
            9
        );
        let prepare = |world: &World| {
            capture
                .prepare_world_patch(world, None, bounds, DisabledLightChannels::Preserve)
                .unwrap()
        };
        let original = Arc::clone(&world.chunks[&position]);
        assert_eq!(other.apply_world_patch(prepare(&world), &mut world), None);
        assert!(Arc::ptr_eq(&original, &world.chunks[&position]));

        let pending = prepare(&world);
        Arc::make_mut(world.chunks.get_mut(&position).unwrap()).status =
            Some("minecraft:features".into());
        let edited = Arc::clone(&world.chunks[&position]);
        assert_eq!(queue.apply_world_patch(pending, &mut world), None);
        assert!(Arc::ptr_eq(&edited, &world.chunks[&position]));

        let previous = world.clone();
        assert_eq!(
            queue.apply_world_patch(prepare(&world), &mut world),
            Some(BTreeSet::from([position]))
        );
        assert!(!Arc::ptr_eq(&edited, &world.chunks[&position]));
        assert!(Arc::ptr_eq(&edited, &previous.chunks[&position]));
        assert!(!world.chunks[&position].block_light_correct);
        assert_eq!(world.light(0, 0, 0, true), Some(15));
    }

    #[test]
    fn captured_world_patch_is_invalidated_by_every_queue_mutation() {
        for operation in 0..4 {
            let mut queue = fresh();
            let (mut world, position, bounds) = patch_world();
            let mut complete = |_, _: LightQueueView<'_>| Some(());
            if operation == 3 {
                for _ in 0..THREADED_LIGHT_BATCH_SIZE - 1 {
                    queue
                        .submit(LightQueueTask::PreUpdate(Vec::new()), &mut complete)
                        .unwrap();
                }
            }
            let prepared = queue
                .capture_columns([position])
                .unwrap()
                .prepare_world_patch(&world, None, bounds, DisabledLightChannels::Preserve)
                .unwrap();
            match operation {
                0 => queue
                    .submit(LightQueueTask::PreUpdate(Vec::new()), &mut complete)
                    .unwrap(),
                1 => {
                    assert_eq!(queue.run_update(&mut complete), Some(0));
                }
                2 => queue.cover_chunk_halo(position).unwrap(),
                _ => {
                    queue
                        .submit(LightQueueTask::PreUpdate(Vec::new()), &mut complete)
                        .unwrap();
                    assert_eq!(queue.pending_tasks(), 0);
                }
            }
            let original = Arc::clone(&world.chunks[&position]);
            assert_eq!(queue.apply_world_patch(prepared, &mut world), None);
            assert!(Arc::ptr_eq(&original, &world.chunks[&position]));
        }
    }

    #[test]
    fn captured_world_patch_rejects_failed_or_exhausted_executor() {
        let mut queue = fresh();
        let (mut world, position, bounds) = patch_world();
        let mut complete = |_, _: LightQueueView<'_>| Some(());
        queue
            .submit(LightQueueTask::PostNotify { completion: 1 }, &mut complete)
            .unwrap();
        let prepared = queue
            .capture_columns([position])
            .unwrap()
            .prepare_world_patch(&world, None, bounds, DisabledLightChannels::Preserve)
            .unwrap();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            queue.run_update(&mut |_, _: LightQueueView<'_>| panic!("callback failure"));
        }));
        assert!(failed.is_err());
        assert!(queue.capture().is_none());
        assert_eq!(queue.apply_world_patch(prepared, &mut world), None);

        let mut queue = fresh();
        queue.revision = u64::MAX;
        let prepared = queue
            .capture_columns([position])
            .unwrap()
            .prepare_world_patch(&world, None, bounds, DisabledLightChannels::Preserve)
            .unwrap();
        assert!(queue.cover_chunk_halo(position).is_none());
        assert!(queue.capture().is_none());
        assert_eq!(queue.apply_world_patch(prepared, &mut world), None);
    }

    #[test]
    fn background_light_patch_cannot_commit_after_an_update() {
        let mut queue = fresh();
        let (mut world, position, bounds) = patch_world();
        let capture = queue.capture_columns([position]).unwrap();
        let source = world.clone();
        let prepare = std::thread::spawn(move || {
            capture.prepare_world_patch(&source, None, bounds, DisabledLightChannels::Preserve)
        });
        queue
            .run_update(&mut |_, _: LightQueueView<'_>| Some(()))
            .unwrap();
        let patch = prepare.join().unwrap().unwrap();
        let original = Arc::clone(&world.chunks[&position]);
        assert_eq!(queue.apply_world_patch(patch, &mut world), None);
        assert!(Arc::ptr_eq(&original, &world.chunks[&position]));
    }

    #[test]
    fn saved_chunk_light_capture_preserves_raw_forms_and_executor_revision() {
        let position = ChunkPos { x: 0, z: 0 };
        let bounds = LightBounds::new(0, 80).unwrap();
        let mut queue = fresh();
        let mut complete = |_, _: LightQueueView<'_>| Some(());
        queue
            .submit(
                LightQueueTask::PreUpdate(vec![
                    QueuedLightEvent::Enable {
                        position,
                        enabled: true,
                        highest_source_y: Some(i32::MIN),
                    },
                    QueuedLightEvent::SectionStatus {
                        position,
                        section_y: 3,
                        nonempty: true,
                    },
                    QueuedLightEvent::Queue {
                        channel: LightChannel::Block,
                        position,
                        section_y: 0,
                        bytes: Some(Arc::new([0; LIGHT_BYTES])),
                    },
                ]),
                &mut complete,
            )
            .unwrap();
        queue.run_update(&mut complete).unwrap();
        let original_sky = queue
            .view()
            .unwrap()
            .data_layer(LightChannel::Sky, position, 2)
            .unwrap()
            .unwrap();
        assert_eq!(original_sky.homogeneous_value(), Some(15));
        let capture = queue
            .capture_chunk_light_for_save(position, bounds)
            .unwrap();
        assert_eq!(capture.position(), position);
        assert_eq!(capture.bounds(), bounds);
        assert_eq!(
            capture
                .sections()
                .iter()
                .map(|section| section.y)
                .collect::<Vec<_>>(),
            (-1..=5).collect::<Vec<_>>()
        );
        let at = |y| {
            capture
                .sections()
                .iter()
                .find(|section| section.y == y)
                .unwrap()
        };
        assert_eq!(at(0).block.as_deref(), Some(&[0; LIGHT_BYTES]));
        assert!(at(2).block.is_none());
        assert_eq!(at(2).sky.as_deref(), Some(&[0xff; LIGHT_BYTES]));
        // Saving materializes a copy, not the original homogeneous layer.
        assert_eq!(
            queue
                .view()
                .unwrap()
                .data_layer(LightChannel::Sky, position, 2)
                .unwrap()
                .unwrap()
                .homogeneous_value(),
            Some(15)
        );
        assert!(queue.chunk_light_capture_is_current(&capture));
        assert!(!fresh().chunk_light_capture_is_current(&capture));
        assert!(
            queue
                .capture_chunk_light_for_save(ChunkPos { x: 4, z: 4 }, bounds)
                .is_none()
        );

        queue
            .submit(
                LightQueueTask::PreEvent(QueuedLightEvent::Queue {
                    channel: LightChannel::Block,
                    position,
                    section_y: 0,
                    bytes: Some(Arc::new([0x23; LIGHT_BYTES])),
                }),
                &mut complete,
            )
            .unwrap();
        assert!(!queue.chunk_light_capture_is_current(&capture));
        // A delivered but unexecuted task does not change the copied data.
        let pending = queue
            .capture_chunk_light_for_save(position, bounds)
            .unwrap();
        assert_eq!(pending.sections(), capture.sections());
        queue.run_update(&mut complete).unwrap();
        assert!(!queue.chunk_light_capture_is_current(&pending));
        let updated = queue
            .capture_chunk_light_for_save(position, bounds)
            .unwrap();
        assert_eq!(
            updated
                .sections()
                .iter()
                .find(|s| s.y == 0)
                .unwrap()
                .block
                .as_deref(),
            Some(&[0x23; LIGHT_BYTES])
        );
        assert_eq!(at(0).block.as_deref(), Some(&[0; LIGHT_BYTES]));
    }

    #[test]
    fn saved_chunk_light_capture_omits_disabled_channels() {
        let position = ChunkPos { x: 0, z: 0 };
        let tracker = QueuedSectionLightTracker::fresh(true, false, [position]).unwrap();
        let queue = ThreadedSectionLightQueue::new(tracker);
        let capture = queue
            .capture_chunk_light_for_save(position, LightBounds::new(0, 16).unwrap())
            .unwrap();
        assert!(
            capture
                .sections()
                .iter()
                .all(|section| section.sky.is_none())
        );
    }

    struct DeferredHooks {
        owner: Arc<()>,
        nonempty: bool,
        highest: i32,
        calls: Vec<String>,
    }

    impl LightQueueHooks for DeferredHooks {
        fn initialize_sections(
            &mut self,
            request: &DeferredLightId,
        ) -> Option<Vec<QueuedLightEvent>> {
            if !request.belongs_to(&self.owner) {
                return None;
            }
            self.calls.push(format!("pre:{}", request.sequence()));
            Some(if self.nonempty {
                vec![QueuedLightEvent::SectionStatus {
                    position: ChunkPos { x: 0, z: 0 },
                    section_y: 0,
                    nonempty: true,
                }]
            } else {
                Vec::new()
            })
        }

        fn initialization(
            &mut self,
            request: &DeferredLightId,
        ) -> Option<DeferredLightInitialization> {
            if !request.belongs_to(&self.owner) {
                return None;
            }
            self.calls
                .push(format!("post:{}:{}", request.sequence(), self.highest));
            Some(DeferredLightInitialization {
                position: ChunkPos { x: 0, z: 0 },
                is_lighted: true,
                highest_source_y: Some(self.highest),
            })
        }

        fn initialized(
            &mut self,
            request: &DeferredLightId,
            view: LightQueueView<'_>,
        ) -> Option<()> {
            view.visible_layer(LightChannel::Block, ChunkPos { x: 0, z: 0 }, 0)??;
            self.calls.push(format!("done:{}", request.sequence()));
            self.highest = 18;
            Some(())
        }

        fn completed(&mut self, completion: u64, _: LightQueueView<'_>) -> Option<()> {
            self.calls.push(format!("external:{completion}"));
            Some(())
        }
    }

    struct CheckHooks {
        world: World,
        sky_sources: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
        checks: Vec<Vec<[i32; 3]>>,
        completions: Vec<u64>,
    }

    impl LightQueueHooks for CheckHooks {
        fn block_checks(&mut self, positions: &[[i32; 3]]) -> Option<LightCheckInputs<'_>> {
            self.checks.push(positions.to_vec());
            Some(LightCheckInputs {
                world: &self.world,
                bounds: LightBounds::new(0, 32)?,
                sky_sources: &self.sky_sources,
            })
        }

        fn completed(&mut self, completion: u64, _: LightQueueView<'_>) -> Option<()> {
            self.completions.push(completion);
            Some(())
        }

        fn source_propagations(
            &mut self,
            _: &[ChunkPos],
            positions: &[[i32; 3]],
        ) -> Option<LightCheckInputs<'_>> {
            self.block_checks(positions)
        }
    }

    fn check_hooks() -> CheckHooks {
        CheckHooks {
            world: World::new("minecraft:overworld"),
            sky_sources: BTreeMap::new(),
            checks: Vec::new(),
            completions: Vec::new(),
        }
    }

    #[test]
    fn block_checks_resolve_at_the_automatic_update_before_post_callbacks() {
        let mut queue = fresh();
        let mut hooks = check_hooks();
        let position = [8, 8, 8];
        queue
            .submit_with_hooks(LightQueueTask::PostNotify { completion: 1 }, &mut hooks)
            .unwrap();
        for _ in 0..2 {
            queue
                .submit_with_hooks(LightQueueTask::PreCheckBlock { position }, &mut hooks)
                .unwrap();
        }
        for _ in 3..THREADED_LIGHT_BATCH_SIZE {
            queue
                .submit_with_hooks(LightQueueTask::PreUpdate(Vec::new()), &mut hooks)
                .unwrap();
        }
        assert_eq!(hooks.checks, [vec![position, position]]);
        assert_eq!(hooks.completions, [1]);
        assert_eq!(queue.pending_tasks(), 0);
        assert!(queue.view().is_some());
    }

    #[test]
    fn block_checks_require_the_observed_world_and_fail_closed() {
        let position = [8, 8, 8];
        let mut queue = fresh();
        let mut complete = |_, _: LightQueueView<'_>| Some(());
        queue
            .submit(LightQueueTask::PreCheckBlock { position }, &mut complete)
            .unwrap();
        assert_eq!(queue.run_update(&mut complete), None);
        assert!(queue.view().is_none());

        let mut queue = fresh();
        let mut hooks = check_hooks();
        queue
            .submit_with_hooks(
                LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                    position: ChunkPos { x: 0, z: 0 },
                    section_y: 0,
                    nonempty: true,
                }),
                &mut hooks,
            )
            .unwrap();
        queue
            .submit_with_hooks(LightQueueTask::PreCheckBlock { position }, &mut hooks)
            .unwrap();
        queue
            .submit_with_hooks(LightQueueTask::PostNotify { completion: 2 }, &mut hooks)
            .unwrap();
        assert_eq!(queue.run_update_with_hooks(&mut hooks), None);
        assert_eq!(hooks.checks, [vec![position]]);
        assert!(hooks.completions.is_empty());
        assert!(queue.view().is_none());
        assert!(queue.try_into_tracker().is_err());
    }

    #[test]
    fn propagation_requires_the_observed_world_and_fails_closed() {
        let position = ChunkPos { x: 0, z: 0 };
        let mut queue = fresh();
        let mut complete = |_, _: LightQueueView<'_>| Some(());
        queue
            .submit(
                LightQueueTask::PrePropagateSources { position },
                &mut complete,
            )
            .unwrap();
        assert_eq!(queue.run_update(&mut complete), None);
        assert!(queue.view().is_none());

        let mut queue = fresh();
        let mut hooks = check_hooks();
        queue
            .submit_with_hooks(
                LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                    position,
                    section_y: 0,
                    nonempty: true,
                }),
                &mut hooks,
            )
            .unwrap();
        queue
            .submit_with_hooks(LightQueueTask::PrePropagateSources { position }, &mut hooks)
            .unwrap();
        queue
            .submit_with_hooks(LightQueueTask::PostNotify { completion: 3 }, &mut hooks)
            .unwrap();
        assert_eq!(queue.run_update_with_hooks(&mut hooks), None);
        assert!(hooks.completions.is_empty());
        assert!(queue.view().is_none());
        assert!(queue.try_into_tracker().is_err());
    }

    fn source_fixture() -> (ThreadedSectionLightQueue, CheckHooks) {
        use crate::loaded::{BLOCK_COUNT, BlockState, Chunk, Section};

        let mut world = World::new("minecraft:the_nether");
        let state = |name: &str| BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        };
        let air = world.intern_state(state("air"));
        let torch = world.intern_state(state("torch"));
        for x in -1..=1 {
            for z in -1..=1 {
                let position = ChunkPos { x, z };
                let sections = (0..2)
                    .map(|y| {
                        (
                            y,
                            Arc::new(Section {
                                blocks: Some(Box::new([air; BLOCK_COUNT])),
                                biomes: None,
                                block_light: None,
                                sky_light: None,
                            }),
                        )
                    })
                    .collect();
                world.chunks.insert(
                    position,
                    Arc::new(Chunk {
                        position,
                        status: Some("minecraft:full".into()),
                        block_light_correct: false,
                        sections,
                    }),
                );
            }
        }
        world.set_block_id(8, 8, 8, torch).unwrap();
        let covered = (-1..=1).flat_map(|x| (-1..=1).map(move |z| ChunkPos { x, z }));
        let tracker = QueuedSectionLightTracker::fresh(true, false, covered).unwrap();
        (
            ThreadedSectionLightQueue::new(tracker),
            CheckHooks {
                world,
                ..check_hooks()
            },
        )
    }

    #[test]
    fn source_and_block_checks_share_one_update() {
        let (mut queue, mut hooks) = source_fixture();
        let position = ChunkPos { x: 0, z: 0 };
        for task in [
            LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                position,
                section_y: 0,
                nonempty: true,
            }),
            LightQueueTask::PrePropagateSources { position },
            LightQueueTask::PreCheckBlock {
                position: [8, 8, 8],
            },
            LightQueueTask::PostNotify { completion: 4 },
        ] {
            queue.submit_with_hooks(task, &mut hooks).unwrap();
        }
        assert_eq!(queue.run_update_with_hooks(&mut hooks), Some(4));
        let view = queue.view().unwrap();
        let snapshot = view.snapshot();
        assert_eq!(snapshot.block_light([8, 8, 8]), Some(14));
        assert_eq!(snapshot.block_light([9, 8, 8]), Some(13));
        assert_eq!(hooks.checks, [vec![[8, 8, 8]]]);
        assert_eq!(hooks.completions, [4]);
    }

    struct LightChunkHooks {
        source: CheckHooks,
        owner: Arc<()>,
        previously_lit: BTreeMap<u64, bool>,
        pre: std::collections::BTreeSet<u64>,
        post: std::collections::BTreeSet<u64>,
        calls: Vec<String>,
    }

    impl LightQueueHooks for LightChunkHooks {
        fn light_chunk(&mut self, request: &DeferredLightId) -> Option<Option<ChunkPos>> {
            if !request.belongs_to(&self.owner) || !self.pre.insert(request.sequence()) {
                return None;
            }
            let lit = *self.previously_lit.get(&request.sequence())?;
            self.calls.push(format!("pre:{}:{lit}", request.sequence()));
            Some((!lit).then_some(ChunkPos { x: 0, z: 0 }))
        }

        fn light_chunk_completed(
            &mut self,
            request: &DeferredLightId,
            view: LightQueueView<'_>,
        ) -> Option<()> {
            if !request.belongs_to(&self.owner)
                || !self.previously_lit.contains_key(&request.sequence())
                || !self.post.insert(request.sequence())
            {
                return None;
            }
            self.calls.push(format!(
                "post:{}:{}",
                request.sequence(),
                view.snapshot().block_light([8, 8, 8])?
            ));
            Some(())
        }

        fn source_propagations(
            &mut self,
            chunks: &[ChunkPos],
            positions: &[[i32; 3]],
        ) -> Option<LightCheckInputs<'_>> {
            self.calls.push(format!("sources:{}", chunks.len()));
            self.source.source_propagations(chunks, positions)
        }

        fn completed(&mut self, completion: u64, _: LightQueueView<'_>) -> Option<()> {
            self.calls.push(format!("external:{completion}"));
            Some(())
        }
    }

    fn light_chunk_hooks(source: CheckHooks, owner: Arc<()>) -> LightChunkHooks {
        LightChunkHooks {
            source,
            owner,
            previously_lit: BTreeMap::from([(1, true), (2, false)]),
            pre: Default::default(),
            post: Default::default(),
            calls: Vec::new(),
        }
    }

    #[test]
    fn deferred_chunk_lighting_propagates_only_the_captured_unlit_requests() {
        let (mut queue, source) = source_fixture();
        let owner = Arc::new(());
        let mut hooks = light_chunk_hooks(source, Arc::clone(&owner));
        let lit = DeferredLightId::new(Arc::clone(&owner), 1);
        let unlit = DeferredLightId::new(owner, 2);
        for task in [
            LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                position: ChunkPos { x: 0, z: 0 },
                section_y: 0,
                nonempty: true,
            }),
            LightQueueTask::PostLightChunk {
                request: lit.clone(),
            },
            LightQueueTask::PreLightChunk {
                request: unlit.clone(),
            },
            LightQueueTask::PreLightChunk { request: lit },
            LightQueueTask::PostLightChunk { request: unlit },
        ] {
            queue.submit_with_hooks(task, &mut hooks).unwrap();
        }
        assert!(hooks.calls.is_empty());
        assert_eq!(queue.run_update_with_hooks(&mut hooks), Some(5));
        assert_eq!(
            hooks.calls,
            [
                "pre:2:false",
                "pre:1:true",
                "sources:1",
                "post:1:14",
                "post:2:14"
            ]
        );
        assert_eq!(hooks.source.checks, [Vec::<[i32; 3]>::new()]);
    }

    #[test]
    fn deferred_chunk_lighting_retains_its_start_decision_when_post_arrives_first() {
        let (mut queue, source) = source_fixture();
        let owner = Arc::new(());
        let mut hooks = light_chunk_hooks(source, Arc::clone(&owner));
        let request = DeferredLightId::new(owner, 2);
        for task in [
            LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                position: ChunkPos { x: 0, z: 0 },
                section_y: 0,
                nonempty: true,
            }),
            LightQueueTask::PostLightChunk {
                request: request.clone(),
            },
        ] {
            queue.submit_with_hooks(task, &mut hooks).unwrap();
        }
        assert_eq!(queue.run_update_with_hooks(&mut hooks), Some(2));
        assert_eq!(hooks.calls, ["post:2:0"]);
        queue
            .submit_with_hooks(LightQueueTask::PreLightChunk { request }, &mut hooks)
            .unwrap();
        assert_eq!(queue.run_update_with_hooks(&mut hooks), Some(1));
        assert_eq!(hooks.calls, ["post:2:0", "pre:2:false", "sources:1"]);
        assert_eq!(
            queue.view().unwrap().snapshot().block_light([8, 8, 8]),
            Some(14)
        );
    }

    #[test]
    fn deferred_chunk_lighting_rejects_an_unrelated_owner() {
        let (mut queue, source) = source_fixture();
        let owner = Arc::new(());
        let mut hooks = light_chunk_hooks(source, owner);
        let request = DeferredLightId::new(Arc::new(()), 1);
        queue
            .submit_with_hooks(LightQueueTask::PreLightChunk { request }, &mut hooks)
            .unwrap();
        assert_eq!(queue.run_update_with_hooks(&mut hooks), None);
        assert!(queue.view().is_none());
        assert!(hooks.calls.is_empty());
    }

    #[test]
    fn deferred_initialization_reads_inputs_at_each_actual_update_phase() {
        let owner = Arc::new(());
        let mut hooks = DeferredHooks {
            owner: Arc::clone(&owner),
            nonempty: false,
            highest: 1,
            calls: Vec::new(),
        };
        let mut queue = fresh();
        let first = DeferredLightId::new(Arc::clone(&owner), 10);
        let second = DeferredLightId::new(owner, 11);
        for task in [
            LightQueueTask::PreInitialize {
                request: first.clone(),
            },
            LightQueueTask::PostInitializeDeferred { request: first },
            LightQueueTask::PostNotify { completion: 7 },
            LightQueueTask::PostInitializeDeferred { request: second },
        ] {
            queue.submit_with_hooks(task, &mut hooks).unwrap();
        }
        assert!(hooks.calls.is_empty());
        hooks.nonempty = true;
        hooks.highest = 2;
        assert_eq!(queue.run_update_with_hooks(&mut hooks), Some(4));
        assert_eq!(
            hooks.calls,
            [
                "pre:10",
                "post:10:2",
                "done:10",
                "external:7",
                "post:11:18",
                "done:11"
            ]
        );
        assert!(queue.has_deferred_changes());
        assert_eq!(queue.run_update_with_hooks(&mut hooks), Some(0));
        assert!(queue.try_into_tracker().is_ok());
    }

    #[test]
    fn deferred_initialization_resolves_at_the_automatic_batch_boundary() {
        let owner = Arc::new(());
        let mut hooks = DeferredHooks {
            owner: Arc::clone(&owner),
            nonempty: true,
            highest: 2,
            calls: Vec::new(),
        };
        let mut queue = fresh();
        queue
            .submit_with_hooks(
                LightQueueTask::PreInitialize {
                    request: DeferredLightId::new(owner, 3),
                },
                &mut hooks,
            )
            .unwrap();
        for _ in 1..THREADED_LIGHT_BATCH_SIZE {
            queue
                .submit_with_hooks(LightQueueTask::PreUpdate(Vec::new()), &mut hooks)
                .unwrap();
        }
        assert_eq!(queue.pending_tasks(), 0);
        assert_eq!(hooks.calls, ["pre:3"]);
    }

    #[test]
    fn deferred_input_rejects_a_missing_or_unrelated_resolver() {
        let owner = Arc::new(());
        let request = DeferredLightId::new(Arc::clone(&owner), 1);
        let mut queue = fresh();
        let mut legacy = |_, _: LightQueueView<'_>| Some(());
        queue
            .submit(
                LightQueueTask::PreInitialize {
                    request: request.clone(),
                },
                &mut legacy,
            )
            .unwrap();
        assert_eq!(queue.run_update(&mut legacy), None);
        assert!(queue.view().is_none());

        let mut queue = fresh();
        let mut hooks = DeferredHooks {
            owner: Arc::new(()),
            nonempty: true,
            highest: 2,
            calls: Vec::new(),
        };
        queue
            .submit_with_hooks(LightQueueTask::PreInitialize { request }, &mut hooks)
            .unwrap();
        assert_eq!(queue.run_update_with_hooks(&mut hooks), None);
        assert!(queue.view().is_none());
        assert!(hooks.calls.is_empty());
    }

    #[test]
    fn pre_tasks_run_before_callbacks_and_post_changes_wait_for_next_update() {
        let position = ChunkPos { x: 0, z: 0 };
        let mut queue = fresh();
        let mut callbacks = Vec::new();
        let mut complete = |id, view: LightQueueView<'_>| {
            let sky = view
                .visible_layer(LightChannel::Sky, position, 1)
                .unwrap()
                .unwrap();
            callbacks.push((id, sky.homogeneous_value()));
            Some(())
        };
        queue
            .submit(LightQueueTask::PostNotify { completion: 1 }, &mut complete)
            .unwrap();
        queue
            .submit(
                LightQueueTask::PostInitialize {
                    position,
                    is_lighted: true,
                    highest_source_y: Some(2),
                    completion: 2,
                },
                &mut complete,
            )
            .unwrap();
        queue
            .submit(
                LightQueueTask::PreUpdate(vec![QueuedLightEvent::SectionStatus {
                    position,
                    section_y: 0,
                    nonempty: true,
                }]),
                &mut complete,
            )
            .unwrap();
        assert_eq!(queue.pending_tasks(), 3);
        assert_eq!(queue.run_update(&mut complete), Some(3));
        drop(complete);
        assert_eq!(callbacks, [(1, Some(0)), (2, Some(0))]);
        assert!(queue.has_deferred_changes());
        let mut queue = match queue.try_into_tracker() {
            Ok(_) => panic!("post-update changes were published too early"),
            Err(queue) => queue,
        };
        let mut unexpected =
            |_, _: LightQueueView<'_>| -> Option<()> { panic!("unexpected callback") };
        assert_eq!(queue.run_update(&mut unexpected), Some(0));
        assert!(!queue.has_deferred_changes());
        assert_eq!(
            queue
                .view()
                .unwrap()
                .visible_layer(LightChannel::Sky, position, 1)
                .unwrap()
                .unwrap()
                .homogeneous_value(),
            Some(15)
        );
        assert!(queue.try_into_tracker().is_ok());
    }

    #[test]
    fn thousandth_task_runs_the_batch_immediately() {
        let mut queue = fresh();
        let mut callbacks = Vec::new();
        let mut complete = |id, _: LightQueueView<'_>| {
            callbacks.push(id);
            Some(())
        };
        for _ in 0..THREADED_LIGHT_BATCH_SIZE - 1 {
            queue
                .submit(LightQueueTask::PreUpdate(Vec::new()), &mut complete)
                .unwrap();
        }
        assert_eq!(queue.pending_tasks(), THREADED_LIGHT_BATCH_SIZE - 1);
        queue
            .submit(
                LightQueueTask::PostNotify { completion: 555 },
                &mut complete,
            )
            .unwrap();
        drop(complete);
        assert_eq!(callbacks, [555]);
        assert_eq!(queue.pending_tasks(), 0);
        assert!(queue.try_into_tracker().is_ok());
    }

    #[test]
    fn unlit_initialization_completes_without_enabling_sources() {
        let position = ChunkPos { x: 0, z: 0 };
        let mut queue = fresh();
        let mut callbacks = Vec::new();
        let mut complete = |id, _: LightQueueView<'_>| {
            callbacks.push(id);
            Some(())
        };
        queue
            .submit(
                LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                    position,
                    section_y: 0,
                    nonempty: true,
                }),
                &mut complete,
            )
            .unwrap();
        queue
            .submit(
                LightQueueTask::PostInitialize {
                    position,
                    is_lighted: false,
                    highest_source_y: None,
                    completion: 9,
                },
                &mut complete,
            )
            .unwrap();
        assert_eq!(queue.run_update(&mut complete), Some(2));
        assert_eq!(queue.run_update(&mut complete), Some(0));
        drop(complete);
        assert_eq!(callbacks, [9]);
        let tracker = match queue.try_into_tracker() {
            Ok(tracker) => tracker,
            Err(_) => panic!("unlit initialization remained pending"),
        };
        assert!(!tracker.active_chunks().contains(&position));
    }

    #[test]
    fn invalid_update_or_panicking_callback_poison_the_queue() {
        let mut queue = fresh();
        let mut completed = Vec::new();
        let mut complete = |id, _: LightQueueView<'_>| {
            completed.push(id);
            Some(())
        };
        queue
            .submit(
                LightQueueTask::PreUpdate(vec![QueuedLightEvent::SectionStatus {
                    position: ChunkPos { x: 3, z: 0 },
                    section_y: 0,
                    nonempty: true,
                }]),
                &mut complete,
            )
            .unwrap();
        assert!(queue.run_update(&mut complete).is_none());
        assert!(
            queue
                .submit(LightQueueTask::PostNotify { completion: 1 }, &mut complete)
                .is_none()
        );
        drop(complete);
        assert!(completed.is_empty());
        assert!(queue.view().is_none());
        assert!(queue.try_into_tracker().is_err());

        let mut queue = fresh();
        let mut complete = |_, _: LightQueueView<'_>| Some(());
        queue
            .submit(
                LightQueueTask::PostInitialize {
                    position: ChunkPos { x: 0, z: 0 },
                    is_lighted: true,
                    highest_source_y: None,
                    completion: 4,
                },
                &mut complete,
            )
            .unwrap();
        assert!(queue.run_update(&mut complete).is_none());
        assert!(queue.view().is_none());
        assert!(queue.try_into_tracker().is_err());

        let mut queue = fresh();
        let mut seen = Vec::new();
        let mut fail_callback = |id, _: LightQueueView<'_>| {
            seen.push(id);
            None
        };
        for completion in [2, 3] {
            queue
                .submit(
                    LightQueueTask::PostNotify { completion },
                    &mut fail_callback,
                )
                .unwrap();
        }
        assert!(queue.run_update(&mut fail_callback).is_none());
        drop(fail_callback);
        assert_eq!(seen, [2]);
        assert!(queue.view().is_none());
        assert!(queue.try_into_tracker().is_err());

        let mut queue = fresh();
        let mut panic_callback =
            |_, _: LightQueueView<'_>| -> Option<()> { panic!("callback failed") };
        queue
            .submit(
                LightQueueTask::PostNotify { completion: 2 },
                &mut panic_callback,
            )
            .unwrap();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                queue.run_update(&mut panic_callback)
            }))
            .is_err()
        );
        assert!(queue.view().is_none());
        assert!(queue.try_into_tracker().is_err());
    }
}
