//! Bind the world-generation and light dispatchers to live holder levels.
//!
//! A generation task captures its holder; a light task resolves the visible
//! holder when its submit command runs. Each dispatcher remains independently
//! stepped, including its worker runnables and scheduling receipts.

use super::*;
use native_world::{
    block_light::LightBounds,
    generation_light::{
        CapturedChunkLight, CapturedLightRevision, ChunkDispatchStep, ChunkPriorityLevels,
        ChunkTaskDispatcher, ChunkTaskPriority, DeferredLightId, DeferredLightInitialization,
        DisabledLightChannels, DispatchedLightTask, LightCheckInputs, LightQueueHooks,
        LightQueueTask, LightQueueView, LightScheduleReceipt, LightTaskReceipt,
        PreparedLightWorldPatch, QueuedLightEvent, QueuedSectionLightTracker,
        ThreadedSectionLightQueue, VisibleLightSnapshot,
    },
    loaded::World,
};
use std::collections::HashMap;

#[derive(Clone)]
enum PriorityHandle {
    Holder(Arc<HolderLevels>),
    Visible(ChunkPos),
}

struct PriorityView<'a> {
    visible: &'a BTreeMap<ChunkPos, Arc<HolderLevels>>,
}

impl ChunkPriorityLevels<PriorityHandle> for PriorityView<'_> {
    fn get(&mut self, handle: &PriorityHandle) -> Option<usize> {
        let level = match handle {
            PriorityHandle::Holder(levels) => levels.queue.load(Ordering::Relaxed),
            PriorityHandle::Visible(position) => self
                .visible
                .get(position)
                .map_or(unloaded_level(), |levels| {
                    levels.queue.load(Ordering::Relaxed)
                }),
        };
        Some(usize::from(level.min(unloaded_level())))
    }

    fn set(&mut self, handle: &PriorityHandle, level: usize) -> Option<()> {
        let PriorityHandle::Holder(levels) = handle else {
            return None;
        };
        let level = u8::try_from(level).ok()?;
        levels.queue.store(level, Ordering::Relaxed);
        Some(())
    }
}

pub(super) trait HolderPrioritySink {
    fn level_change(
        &mut self,
        position: ChunkPos,
        levels: Arc<HolderLevels>,
        ticket_level: u8,
    ) -> Result<()>;
}

/// One world's independently stepped generation and light dispatchers.
/// Their shared queue levels follow the holder instance, not its position.
pub struct HolderTaskDispatchers<T> {
    owner: LoadingHoldersOwner,
    identity: Arc<()>,
    generation: ChunkTaskDispatcher<T, PriorityHandle>,
    light: ChunkTaskDispatcher<LightQueueTask, PriorityHandle>,
    light_executor: Option<Arc<()>>,
    light_tasks_submitted: bool,
    saved_light_routing: Option<SavedLightRouting>,
}

struct SavedLightRouting {
    reader: Arc<()>,
    trusted: bool,
    dispatched: HashMap<LightTaskReceipt, LightQueueTask>,
}

impl SavedLightRouting {
    fn invalidate(&mut self) {
        self.trusted = false;
        self.dispatched.clear();
    }
}

impl<T> HolderTaskDispatchers<T> {
    /// Attach before creating holders so no ticket-level notification is lost.
    pub fn attach(holders: &mut LoadingHolders) -> Result<Self> {
        holders.check_status_tracking()?;
        ensure!(
            holders.status_tracking.is_some() && holders.holders.is_empty(),
            "priority dispatchers require an empty status-tracked coordinator"
        );
        ensure!(
            holders.priority_tracking.is_none(),
            "priority dispatchers are already attached"
        );
        let identity = Arc::new(());
        holders.priority_tracking = Some(Arc::clone(&identity));
        let count = usize::from(unloaded_level()) + 1;
        Ok(Self {
            owner: holders.owner(),
            identity,
            generation: ChunkTaskDispatcher::new(count),
            light: ChunkTaskDispatcher::new(count),
            light_executor: None,
            light_tasks_submitted: false,
            saved_light_routing: None,
        })
    }

    pub(super) fn validate(&self, holders: &LoadingHolders) -> Result<()> {
        holders.check_status_tracking()?;
        ensure!(
            holders.belongs_to_owner(&self.owner)
                && holders
                    .priority_tracking
                    .as_ref()
                    .is_some_and(|identity| Arc::ptr_eq(identity, &self.identity)),
            "priority dispatchers belong to another holder coordinator"
        );
        Ok(())
    }

    /// The generation dispatcher reads this exact holder's queue level when
    /// its submit command runs, even if that holder is replaced in the map.
    pub fn submit_generation(
        &mut self,
        holders: &LoadingHolders,
        identity: HolderIdentity,
        task: T,
    ) -> Result<()> {
        self.validate(holders)?;
        let position = holders.position(identity)?;
        let levels = Arc::clone(&holders.holders[&position].levels);
        self.generation.submit(
            position,
            ChunkTaskPriority::Supplied(PriorityHandle::Holder(levels)),
            task,
        )?;
        Ok(())
    }

    /// Light's priority supplier instead resolves the currently visible map.
    pub fn submit_light(
        &mut self,
        holders: &LoadingHolders,
        position: ChunkPos,
        task: LightQueueTask,
    ) -> Result<()> {
        self.validate(holders)?;
        self.light.submit(
            position,
            ChunkTaskPriority::Supplied(PriorityHandle::Visible(position)),
            task,
        )?;
        self.light_tasks_submitted = true;
        if let Some(routing) = &mut self.saved_light_routing {
            routing.invalidate();
        }
        Ok(())
    }

    /// Some Java light operations supply a fixed priority rather than a holder.
    pub fn submit_light_fixed(
        &mut self,
        holders: &LoadingHolders,
        position: ChunkPos,
        priority: usize,
        task: LightQueueTask,
    ) -> Result<()> {
        self.validate(holders)?;
        self.light
            .submit(position, ChunkTaskPriority::Fixed(priority), task)?;
        self.light_tasks_submitted = true;
        if let Some(routing) = &mut self.saved_light_routing {
            routing.invalidate();
        }
        Ok(())
    }

    pub(crate) fn submit_saved_light(
        &mut self,
        holders: &LoadingHolders,
        reader: &Arc<()>,
        position: ChunkPos,
        task: LightQueueTask,
    ) -> Result<()> {
        self.validate_saved_light_submission(holders, reader)?;
        self.light.submit(
            position,
            ChunkTaskPriority::Supplied(PriorityHandle::Visible(position)),
            task,
        )?;
        self.light_tasks_submitted = true;
        Ok(())
    }

    pub(crate) fn submit_saved_light_fixed(
        &mut self,
        holders: &LoadingHolders,
        reader: &Arc<()>,
        position: ChunkPos,
        priority: usize,
        task: LightQueueTask,
    ) -> Result<()> {
        self.validate_saved_light_submission(holders, reader)?;
        self.light
            .submit(position, ChunkTaskPriority::Fixed(priority), task)?;
        self.light_tasks_submitted = true;
        Ok(())
    }

    fn validate_saved_light_submission(
        &self,
        holders: &LoadingHolders,
        reader: &Arc<()>,
    ) -> Result<()> {
        self.validate(holders)?;
        ensure!(
            self.saved_light_routing
                .as_ref()
                .is_some_and(|routing| Arc::ptr_eq(&routing.reader, reader)),
            "saved light submission belongs to another reader"
        );
        Ok(())
    }

    pub fn step_generation(
        &mut self,
        holders: &LoadingHolders,
    ) -> Result<Option<ChunkDispatchStep<T>>> {
        self.validate(holders)?;
        Ok(self.generation.step(&mut PriorityView {
            visible: &holders.visible_holders,
        })?)
    }

    pub fn step_light(
        &mut self,
        holders: &LoadingHolders,
    ) -> Result<Option<ChunkDispatchStep<LightQueueTask>>> {
        self.validate(holders)?;
        let step = self.light.step(&mut PriorityView {
            visible: &holders.visible_holders,
        })?;
        if let (Some(routing), Some(ChunkDispatchStep::Dispatched { tasks, .. })) =
            (&mut self.saved_light_routing, &step)
        {
            if routing.trusted {
                for task in tasks {
                    if routing
                        .dispatched
                        .insert(task.receipt, task.task.clone())
                        .is_some()
                    {
                        routing.invalidate();
                        break;
                    }
                }
            }
        }
        Ok(step)
    }

    pub fn finish_generation_scheduling(&mut self, receipt: LightScheduleReceipt) -> Result<()> {
        Ok(self.generation.finish_scheduling(receipt)?)
    }

    pub fn finish_light_scheduling(&mut self, receipt: LightScheduleReceipt) -> Result<()> {
        Ok(self.light.finish_scheduling(receipt)?)
    }

    pub fn complete_generation(&mut self, receipt: LightTaskReceipt) -> Result<()> {
        Ok(self.generation.complete(receipt)?)
    }

    /// Manual completion is only available before an executor is attached.
    /// Once attached, its runnable must enqueue the task before acknowledging it.
    pub fn complete_light(&mut self, receipt: LightTaskReceipt) -> Result<()> {
        ensure!(
            self.light_executor.is_none(),
            "light tasks must run through the attached executor"
        );
        Ok(self.light.complete(receipt)?)
    }
}

/// One observed section-light executor bound to a holder dispatcher.
///
/// The owner must deliver dispatched runnables and choose update boundaries in
/// their actual execution order. This does not infer source propagation, live
/// chunk changes, or saved-data submission. A bound reader also ties this
/// executor to its captured world revision.
/// A light stage may be completed only by a post-update callback.
pub struct HolderLightExecutor {
    identity: Arc<()>,
    queue: ThreadedSectionLightQueue,
    failed: bool,
    saved_reader: Option<BoundSavedLightReader>,
    saved_light_routing_trusted: bool,
}

#[derive(Clone)]
struct BoundSavedLightReader {
    identity: Arc<()>,
    stamp: WorldReadStamp,
}

/// A selected visible revision tied to its holder executor and saved reader.
/// This does not prove that the captured columns include every relevant event.
#[derive(Clone)]
pub struct HolderLightCapture {
    engine: CapturedLightRevision,
    reader: Option<BoundSavedLightReader>,
}

/// Copied raw light layers tied to one saved reader and engine revision.
/// This alone does not certify that all chunk or light tasks have completed.
#[derive(Clone)]
pub struct HolderSavedChunkLight {
    engine: CapturedChunkLight,
    reader: BoundSavedLightReader,
}

/// A prepared world patch that can only be committed by its original engine
/// under a read lease for the captured saved-world revision.
pub struct PreparedHolderLightWorldPatch {
    engine: PreparedLightWorldPatch,
    reader: Option<BoundSavedLightReader>,
}

impl HolderLightCapture {
    pub fn snapshot(&self) -> &VisibleLightSnapshot {
        self.engine.snapshot()
    }

    /// Preparation may run away from the executor. The previous world and
    /// light, if supplied, must be a pair previously published together.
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
    ) -> Option<PreparedHolderLightWorldPatch> {
        Some(PreparedHolderLightWorldPatch {
            engine: self
                .engine
                .prepare_world_patch(world, previous, bounds, disabled)?,
            reader: self.reader.clone(),
        })
    }
}

struct LightUpdateGuard<'a> {
    holders: &'a mut LoadingHolders,
    succeeded: bool,
}

/// Resolve deferred inputs at the actual light update, including automatic
/// 1,000-task updates. The caller must provide the complete observed task and
/// world history for this executor; an unavailable input fails the executor.
pub trait HolderLightHooks {
    /// Observe the newly published engine arrays before post-update futures.
    fn published(
        &mut self,
        _holders: &mut LoadingHolders,
        _view: LightQueueView<'_>,
    ) -> Result<()> {
        Ok(())
    }

    fn initialize_sections(
        &mut self,
        _holders: &mut LoadingHolders,
        _request: &DeferredLightId,
    ) -> Result<Vec<QueuedLightEvent>> {
        anyhow::bail!("deferred light input requires its owner")
    }

    fn initialization(
        &mut self,
        _holders: &mut LoadingHolders,
        _request: &DeferredLightId,
    ) -> Result<DeferredLightInitialization> {
        anyhow::bail!("deferred light input requires its owner")
    }

    fn initialized(
        &mut self,
        _holders: &mut LoadingHolders,
        _request: &DeferredLightId,
        _view: LightQueueView<'_>,
    ) -> Result<()> {
        anyhow::bail!("deferred light completion requires its owner")
    }

    fn light_chunk(
        &mut self,
        _holders: &mut LoadingHolders,
        _request: &DeferredLightId,
    ) -> Result<Option<ChunkPos>> {
        anyhow::bail!("deferred chunk lighting requires its owner")
    }

    fn light_chunk_completed(
        &mut self,
        _holders: &mut LoadingHolders,
        _request: &DeferredLightId,
        _view: LightQueueView<'_>,
    ) -> Result<()> {
        anyhow::bail!("deferred chunk lighting completion requires its owner")
    }

    fn block_checks(
        &mut self,
        _holders: &mut LoadingHolders,
        _positions: &[[i32; 3]],
    ) -> Result<LightCheckInputs<'_>> {
        anyhow::bail!("block checks require their observed world")
    }

    fn source_propagations(
        &mut self,
        _holders: &mut LoadingHolders,
        _chunks: &[ChunkPos],
        _checks: &[[i32; 3]],
    ) -> Result<LightCheckInputs<'_>> {
        anyhow::bail!("source propagation requires its observed world")
    }

    fn completed(
        &mut self,
        holders: &mut LoadingHolders,
        completion: u64,
        view: LightQueueView<'_>,
    ) -> Result<()>;
}

struct ExternalHolderLightCallbacks<'a, F>(&'a mut F);

impl<F> HolderLightHooks for ExternalHolderLightCallbacks<'_, F>
where
    F: for<'a> FnMut(&mut LoadingHolders, u64, LightQueueView<'a>) -> Result<()>,
{
    fn completed(
        &mut self,
        holders: &mut LoadingHolders,
        completion: u64,
        view: LightQueueView<'_>,
    ) -> Result<()> {
        (self.0)(holders, completion, view)
    }
}

struct HolderQueueHooks<'a, H> {
    holders: &'a mut LoadingHolders,
    hooks: &'a mut H,
    error: Option<anyhow::Error>,
}

impl<H: HolderLightHooks> HolderQueueHooks<'_, H> {
    fn call<T>(
        &mut self,
        operation: impl FnOnce(&mut H, &mut LoadingHolders) -> Result<T>,
    ) -> Option<T> {
        match operation(self.hooks, self.holders) {
            Ok(result) => Some(result),
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }
}

impl<H: HolderLightHooks> LightQueueHooks for HolderQueueHooks<'_, H> {
    fn published(&mut self, view: LightQueueView<'_>) -> Option<()> {
        self.call(|hooks, holders| hooks.published(holders, view))
    }

    fn initialize_sections(&mut self, request: &DeferredLightId) -> Option<Vec<QueuedLightEvent>> {
        self.call(|hooks, holders| hooks.initialize_sections(holders, request))
    }

    fn initialization(&mut self, request: &DeferredLightId) -> Option<DeferredLightInitialization> {
        self.call(|hooks, holders| hooks.initialization(holders, request))
    }

    fn initialized(&mut self, request: &DeferredLightId, view: LightQueueView<'_>) -> Option<()> {
        self.call(|hooks, holders| hooks.initialized(holders, request, view))
    }

    fn light_chunk(&mut self, request: &DeferredLightId) -> Option<Option<ChunkPos>> {
        self.call(|hooks, holders| hooks.light_chunk(holders, request))
    }

    fn light_chunk_completed(
        &mut self,
        request: &DeferredLightId,
        view: LightQueueView<'_>,
    ) -> Option<()> {
        self.call(|hooks, holders| hooks.light_chunk_completed(holders, request, view))
    }

    fn block_checks(&mut self, positions: &[[i32; 3]]) -> Option<LightCheckInputs<'_>> {
        match self.hooks.block_checks(self.holders, positions) {
            Ok(inputs) => Some(inputs),
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    fn source_propagations(
        &mut self,
        chunks: &[ChunkPos],
        checks: &[[i32; 3]],
    ) -> Option<LightCheckInputs<'_>> {
        match self.hooks.source_propagations(self.holders, chunks, checks) {
            Ok(inputs) => Some(inputs),
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    fn completed(&mut self, completion: u64, view: LightQueueView<'_>) -> Option<()> {
        self.call(|hooks, holders| hooks.completed(holders, completion, view))
    }
}

impl Drop for LightUpdateGuard<'_> {
    fn drop(&mut self) {
        if !self.succeeded {
            self.holders.fail_status_tracking();
        }
    }
}

impl HolderLightExecutor {
    /// A lost or partially submitted input invalidates this engine's history.
    pub(crate) fn invalidate(&mut self) {
        self.failed = true;
    }

    /// Attach before any light task is submitted so no earlier task is missed.
    /// The supplied tracker must reflect all earlier events of this engine.
    pub fn attach<T>(
        holders: &LoadingHolders,
        dispatchers: &mut HolderTaskDispatchers<T>,
        tracker: QueuedSectionLightTracker,
    ) -> Result<Self> {
        dispatchers.validate(holders)?;
        ensure!(
            !dispatchers.light_tasks_submitted && dispatchers.light_executor.is_none(),
            "light executor must attach once before submitting light tasks"
        );
        let identity = Arc::new(());
        dispatchers.light_executor = Some(Arc::clone(&identity));
        Ok(Self {
            identity,
            queue: ThreadedSectionLightQueue::new(tracker),
            failed: false,
            saved_reader: None,
            saved_light_routing_trusted: true,
        })
    }

    pub(crate) fn bind_saved_reader<T>(
        &mut self,
        holders: &LoadingHolders,
        dispatchers: &mut HolderTaskDispatchers<T>,
        has_sky: bool,
        stamp: &WorldReadStamp,
    ) -> Result<Arc<()>> {
        self.validate(holders, dispatchers)?;
        let view = self.queue.view().context("light engine is unavailable")?;
        ensure!(
            self.saved_reader.is_none()
                && !dispatchers.light_tasks_submitted
                && stamp.is_current()
                && self.queue.is_fresh()
                && view.snapshot().has_block_channel()
                && view.snapshot().has_sky_channel() == has_sky,
            "saved light reader requires a fresh matching engine"
        );
        let identity = Arc::new(());
        self.saved_reader = Some(BoundSavedLightReader {
            identity: Arc::clone(&identity),
            stamp: stamp.clone(),
        });
        dispatchers.saved_light_routing = Some(SavedLightRouting {
            reader: Arc::clone(&identity),
            trusted: true,
            dispatched: HashMap::new(),
        });
        Ok(identity)
    }

    /// Check only the provenance of work routed through this bound reader.
    /// This does not prove that all required session events were submitted,
    /// that work has settled, or that a changed chunk is safe to save.
    pub(crate) fn validate_saved_light_routing<T>(
        &self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        reader: &Arc<()>,
    ) -> Result<()> {
        self.validate_saved_reader(holders, dispatchers, reader)?;
        ensure!(
            self.saved_light_routing_trusted
                && dispatchers
                    .saved_light_routing
                    .as_ref()
                    .is_some_and(|routing| {
                        routing.trusted && Arc::ptr_eq(&routing.reader, reader)
                    }),
            "saved light task routing is incomplete or was modified"
        );
        Ok(())
    }

    pub(crate) fn validate_saved_reader<T>(
        &self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        identity: &Arc<()>,
    ) -> Result<()> {
        self.validate(holders, dispatchers)?;
        ensure!(
            self.belongs_to_saved_reader(identity),
            "saved light reader belongs to another engine"
        );
        Ok(())
    }

    pub(crate) fn belongs_to_saved_reader(&self, identity: &Arc<()>) -> bool {
        self.saved_reader
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.identity, identity))
    }

    fn validate<T>(
        &self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
    ) -> Result<()> {
        ensure!(!self.failed, "holder light executor has failed");
        ensure!(self.saved_world_current(), "saved light world changed");
        dispatchers.validate(holders)?;
        ensure!(
            dispatchers
                .light_executor
                .as_ref()
                .is_some_and(|identity| Arc::ptr_eq(identity, &self.identity)),
            "light executor belongs to another dispatcher"
        );
        Ok(())
    }

    /// Expose only the last completed light update, never partial state. A
    /// caller using a bound saved world must retain its read lease while using
    /// this view; the epoch may change immediately after this method returns.
    pub fn view(&self) -> Option<LightQueueView<'_>> {
        if self.failed || !self.saved_world_current() {
            None
        } else {
            self.queue.view()
        }
    }

    /// Capture known columns under the bound saved-world read lease. Column
    /// bytes are shared; an unknown position rejects the read. A writer may
    /// invalidate the captured epoch as soon as validation has succeeded.
    pub fn capture_columns<T>(
        &self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<HolderLightCapture> {
        let _lease = self
            .saved_reader
            .as_ref()
            .map(|reader| reader.stamp.lock_current())
            .transpose()?;
        self.validate(holders, dispatchers)?;
        Ok(HolderLightCapture {
            engine: self
                .queue
                .capture_columns(positions)
                .context("light columns are unavailable")?,
            reader: self.saved_reader.clone(),
        })
    }

    /// Copy a saved world's raw light layers under its current read lease.
    /// This captures the present engine state, including any queued layers;
    /// pending tasks and deferred post-update changes are not run implicitly.
    pub fn capture_saved_chunk_light<T>(
        &self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        position: ChunkPos,
        bounds: LightBounds,
    ) -> Result<HolderSavedChunkLight> {
        let reader = self
            .saved_reader
            .as_ref()
            .context("saved light reader is not bound")?;
        let _lease = reader.stamp.lock_current()?;
        self.validate(holders, dispatchers)?;
        let engine = self
            .queue
            .capture_chunk_light_for_save(position, bounds)
            .context("saved chunk light is unavailable")?;
        ensure!(
            reader.stamp.is_current(),
            "saved light world changed during capture"
        );
        Ok(HolderSavedChunkLight {
            engine,
            reader: reader.clone(),
        })
    }

    /// Use a capture only while its original reader and engine are unchanged.
    /// The callback must produce an in-memory result without changing external
    /// state; a writer can invalidate the epoch while waiting for this lease.
    /// Complete light history and chunk state still require separate proof.
    pub fn with_saved_chunk_light<T, R>(
        &self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        capture: &HolderSavedChunkLight,
        prepare: impl FnOnce(&CapturedChunkLight) -> Result<R>,
    ) -> Result<R> {
        let reader = self
            .saved_reader
            .as_ref()
            .context("saved light reader is not bound")?;
        ensure!(
            Arc::ptr_eq(&reader.identity, &capture.reader.identity)
                && reader.stamp.same_revision(&capture.reader.stamp),
            "saved light reader changed since capture"
        );
        let _lease = reader.stamp.lock_current()?;
        self.validate(holders, dispatchers)?;
        ensure!(
            self.queue.chunk_light_capture_is_current(&capture.engine),
            "light engine changed since capture"
        );
        let result = prepare(&capture.engine)?;
        ensure!(
            reader.stamp.is_current(),
            "saved light world changed during preparation"
        );
        Ok(result)
    }

    /// Prepare an in-memory result at an observed idle boundary. Both the
    /// dispatcher's queued commands and already-dispatched runnables matter;
    /// the executor can also retain post-update changes after its task queue
    /// becomes empty. This does not establish the completeness of the event
    /// history or authorize saving.
    pub(crate) fn with_settled_saved_chunk_light<T, R>(
        &self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        reader_identity: &Arc<()>,
        position: ChunkPos,
        bounds: LightBounds,
        prepare: impl FnOnce(&CapturedChunkLight) -> Result<R>,
    ) -> Result<R> {
        let reader = self
            .saved_reader
            .as_ref()
            .context("saved light reader is not bound")?;
        ensure!(
            Arc::ptr_eq(&reader.identity, reader_identity),
            "saved light reader belongs to another engine"
        );
        let _lease = reader.stamp.lock_current()?;
        self.validate(holders, dispatchers)?;
        ensure!(
            !dispatchers.light.has_work()?
                && dispatchers.light.pending_batches()? == 0
                && self.queue.pending_tasks() == 0
                && !self.queue.has_deferred_changes(),
            "saved light tasks have not settled"
        );
        let capture = self
            .queue
            .capture_chunk_light_for_save(position, bounds)
            .context("saved chunk light is unavailable")?;
        let result = prepare(&capture)?;
        ensure!(
            reader.stamp.is_current(),
            "saved light world changed during preparation"
        );
        Ok(result)
    }

    /// Apply only while the executor, its reader and covered chunks are still
    /// unchanged. A saved-world read lease prevents file replacement during
    /// publication, although a waiting writer may already advance the epoch.
    /// The caller must independently validate session identity, source
    /// metadata and complete light history; this does not set the chunk's
    /// light-correct flag or authorize saving.
    pub fn apply_world_patch<T>(
        &self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        prepared: PreparedHolderLightWorldPatch,
        world: &mut World,
    ) -> Result<BTreeSet<ChunkPos>> {
        let saved = match (&self.saved_reader, &prepared.reader) {
            (None, None) => None,
            (Some(current), Some(captured))
                if Arc::ptr_eq(&current.identity, &captured.identity)
                    && current.stamp.same_revision(&captured.stamp) =>
            {
                Some(&current.stamp)
            }
            _ => anyhow::bail!("saved light reader changed since capture"),
        };
        let _lease = saved.map(WorldReadStamp::lock_current).transpose()?;
        self.validate(holders, dispatchers)?;
        self.queue
            .apply_world_patch(prepared.engine, world)
            .context("light engine or covered world chunks changed since capture")
    }

    pub fn pending_tasks(&self) -> Option<usize> {
        (!self.failed && self.saved_world_current()).then(|| self.queue.pending_tasks())
    }

    fn saved_world_current(&self) -> bool {
        self.saved_reader
            .as_ref()
            .is_none_or(|reader| reader.stamp.is_current())
    }

    /// Include columns affected by a later section-status event. The owner
    /// must already have observed all earlier events in these columns.
    pub fn cover_chunk_halo<T>(
        &mut self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        position: ChunkPos,
    ) -> Result<()> {
        self.validate(holders, dispatchers)?;
        if self.saved_reader.is_some() {
            self.saved_light_routing_trusted = false;
        }
        self.queue
            .cover_chunk_halo(position)
            .context("cannot extend light engine coverage")
    }

    pub(crate) fn cover_saved_chunk_halo<T>(
        &mut self,
        holders: &LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        reader: &Arc<()>,
        position: ChunkPos,
    ) -> Result<()> {
        self.validate_saved_reader(holders, dispatchers, reader)?;
        self.queue
            .cover_chunk_halo(position)
            .context("cannot extend light engine coverage")
    }

    /// Run one dispatched worker runnable. Its receipt completes after the
    /// enqueue and any automatic 1,000-task update finish successfully. The
    /// caller independently finishes the dispatcher's scheduling receipt.
    pub fn run_task<T, F>(
        &mut self,
        holders: &mut LoadingHolders,
        dispatchers: &mut HolderTaskDispatchers<T>,
        task: DispatchedLightTask,
        complete: &mut F,
    ) -> Result<()>
    where
        F: for<'a> FnMut(&mut LoadingHolders, u64, LightQueueView<'a>) -> Result<()>,
    {
        self.run_task_with_hooks(
            holders,
            dispatchers,
            task,
            &mut ExternalHolderLightCallbacks(complete),
        )
    }

    pub fn run_task_with_hooks<T, H: HolderLightHooks>(
        &mut self,
        holders: &mut LoadingHolders,
        dispatchers: &mut HolderTaskDispatchers<T>,
        task: DispatchedLightTask,
        hooks: &mut H,
    ) -> Result<()> {
        self.run_task_inner(holders, dispatchers, task, hooks, None)
    }

    pub(crate) fn run_saved_task_with_hooks<T, H: HolderLightHooks>(
        &mut self,
        holders: &mut LoadingHolders,
        dispatchers: &mut HolderTaskDispatchers<T>,
        reader: &Arc<()>,
        task: DispatchedLightTask,
        hooks: &mut H,
    ) -> Result<()> {
        self.run_task_inner(holders, dispatchers, task, hooks, Some(reader))
    }

    fn run_task_inner<T, H: HolderLightHooks>(
        &mut self,
        holders: &mut LoadingHolders,
        dispatchers: &mut HolderTaskDispatchers<T>,
        task: DispatchedLightTask,
        hooks: &mut H,
        reader: Option<&Arc<()>>,
    ) -> Result<()> {
        self.validate(holders, dispatchers)?;
        if let Some(reader) = reader {
            self.validate_saved_reader(holders, dispatchers, reader)?;
        } else if self.saved_reader.is_some() {
            self.saved_light_routing_trusted = false;
        }
        dispatchers.light.validate_task_receipt(task.receipt)?;
        if let Some(routing) = &mut dispatchers.saved_light_routing {
            if routing.trusted {
                let same_reader = reader.is_some_and(|reader| Arc::ptr_eq(&routing.reader, reader));
                let same_task = routing
                    .dispatched
                    .remove(&task.receipt)
                    .is_some_and(|expected| expected == task.task);
                if !same_reader || !same_task {
                    routing.invalidate();
                }
            }
        }
        self.failed = true;
        let mut guard = LightUpdateGuard {
            holders,
            succeeded: false,
        };
        let (result, callback_error) = {
            let mut adapter = HolderQueueHooks {
                holders: &mut *guard.holders,
                hooks,
                error: None,
            };
            let result = self.queue.submit_with_hooks(task.task, &mut adapter);
            (result, adapter.error)
        };
        result.ok_or_else(|| {
            callback_error.unwrap_or_else(|| anyhow::anyhow!("section light update failed"))
        })?;
        ensure!(self.saved_world_current(), "saved light world changed");
        dispatchers.light.complete(task.receipt)?;
        guard.succeeded = true;
        self.failed = false;
        Ok(())
    }

    /// Drain at a boundary observed by the executor owner, not at an inferred
    /// chunk or frame boundary. Callbacks run after the single storage update.
    pub fn run_update<T, F>(
        &mut self,
        holders: &mut LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        complete: &mut F,
    ) -> Result<usize>
    where
        F: for<'a> FnMut(&mut LoadingHolders, u64, LightQueueView<'a>) -> Result<()>,
    {
        self.run_update_with_hooks(
            holders,
            dispatchers,
            &mut ExternalHolderLightCallbacks(complete),
        )
    }

    pub fn run_update_with_hooks<T, H: HolderLightHooks>(
        &mut self,
        holders: &mut LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        hooks: &mut H,
    ) -> Result<usize> {
        self.run_update_inner(holders, dispatchers, hooks, None)
    }

    pub(crate) fn run_saved_update_with_hooks<T, H: HolderLightHooks>(
        &mut self,
        holders: &mut LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        reader: &Arc<()>,
        hooks: &mut H,
    ) -> Result<usize> {
        self.run_update_inner(holders, dispatchers, hooks, Some(reader))
    }

    fn run_update_inner<T, H: HolderLightHooks>(
        &mut self,
        holders: &mut LoadingHolders,
        dispatchers: &HolderTaskDispatchers<T>,
        hooks: &mut H,
        reader: Option<&Arc<()>>,
    ) -> Result<usize> {
        self.validate(holders, dispatchers)?;
        if let Some(reader) = reader {
            self.validate_saved_reader(holders, dispatchers, reader)?;
        } else if self.saved_reader.is_some() {
            self.saved_light_routing_trusted = false;
        }
        self.failed = true;
        let mut guard = LightUpdateGuard {
            holders,
            succeeded: false,
        };
        let (result, callback_error) = {
            let mut adapter = HolderQueueHooks {
                holders: &mut *guard.holders,
                hooks,
                error: None,
            };
            let result = self.queue.run_update_with_hooks(&mut adapter);
            (result, adapter.error)
        };
        let count = result.ok_or_else(|| {
            callback_error.unwrap_or_else(|| anyhow::anyhow!("section light update failed"))
        })?;
        ensure!(self.saved_world_current(), "saved light world changed");
        guard.succeeded = true;
        self.failed = false;
        Ok(count)
    }
}

impl HolderTaskDispatchers<GenerationRequest> {
    /// Move one actual holder request into the generation dispatcher. If the
    /// dispatcher has failed, return the request to the holder's queue.
    pub fn submit_next_generation(&mut self, holders: &mut LoadingHolders) -> Result<bool> {
        self.validate(holders)?;
        let Some(request) = holders.next_generation_work() else {
            return Ok(false);
        };
        let position = request.identity().0;
        let levels = Arc::clone(&holders.holders[&position].levels);
        match self.generation.try_submit(
            position,
            ChunkTaskPriority::Supplied(PriorityHandle::Holder(levels)),
            request,
        ) {
            Ok(()) => Ok(true),
            Err((error, request)) => {
                match request {
                    GenerationRequest::Full(request) => {
                        holders.defer_generation_request(request)?
                    }
                    GenerationRequest::Stage(request) => holders.defer_stage_generation(request)?,
                }
                Err(error.into())
            }
        }
    }
}

impl<T> HolderPrioritySink for HolderTaskDispatchers<T> {
    fn level_change(
        &mut self,
        position: ChunkPos,
        levels: Arc<HolderLevels>,
        ticket_level: u8,
    ) -> Result<()> {
        ensure!(
            ticket_level <= unloaded_level(),
            "holder queue level is outside the Java priority range"
        );
        self.generation.reprioritize(
            position,
            PriorityHandle::Holder(Arc::clone(&levels)),
            usize::from(ticket_level),
        )?;
        self.light.reprioritize(
            position,
            PriorityHandle::Holder(levels),
            usize::from(ticket_level),
        )?;
        Ok(())
    }
}

impl LoadingHolders {
    fn check_holder_priorities(&self) -> Result<()> {
        self.check_status_tracking()?;
        ensure!(
            self.priority_tracking.is_some(),
            "holder priority dispatchers are not attached"
        );
        Ok(())
    }

    pub fn holder_queue_level(&self, identity: HolderIdentity) -> Result<u8> {
        self.check_holder_priorities()?;
        let position = self.position(identity)?;
        Ok(self.holders[&position].levels.queue.load(Ordering::Relaxed))
    }

    /// Java's light supplier reads the published map, with the last queue
    /// priority as a fallback for a holder that is not yet visible.
    pub fn visible_queue_level(&self, position: ChunkPos) -> Result<u8> {
        self.check_holder_priorities()?;
        Ok(self
            .visible_holders
            .get(&position)
            .map_or(unloaded_level(), |levels| {
                levels.queue.load(Ordering::Relaxed).min(unloaded_level())
            }))
    }
}
