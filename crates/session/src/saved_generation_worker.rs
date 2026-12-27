//! Read an existing FULL chunk for its saved generation stages.
//!
//! The decoded result can be inspected before it is attached to the live
//! session. An optional bound light executor receives saved data before the
//! result is exposed. EMPTY still waits for attachment; POI reconciliation and
//! subsequent light stages must be connected before changing that boundary.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread,
};

use anyhow::{Context, Result, ensure};
use native_persistence::{
    nbt,
    save::{WorldIoBusy, WorldReadStamp, WorldSessionGuard},
    world::{DimensionId, LoadedChunk, TARGET_DATA_VERSION, WorldReader},
};
use native_resources::packs::ResourceId;
use native_world::{
    block_light::LightBounds,
    generation_light::{LightQueueTask, QueuedLightEvent, QueuedSectionLightTracker},
    loaded::ChunkPos,
};

pub use crate::saved_structure_loader::SavedStructureResources;

use crate::{
    accessible_chunk::GenerationFutureResult,
    generation_task::{
        GenerationDispatch, GenerationDispatchError, GenerationStepMode, GenerationTaskPoll,
        GenerationTaskRunner, GenerationTaskWorker, GenerationTaskWorkerIdentity,
    },
    loaded::{LoadedSession, SavedPoiData},
    loading_holders::{
        HolderLightExecutor, HolderTaskDispatchers, LoadingHolders, LoadingHoldersOwner,
        StartedGenerationStage,
    },
    saved_structure_loader::SavedStructureLoader,
    structure_check::{StructureStorageScan, scan_saved_starts},
    ticking_preparation::LoadedStructureStarts,
    worldgen::schedule::GenerationStage,
};

const READER_QUEUE: usize = 8;
const MAX_PENDING: usize = 128;
const REAP_PER_SERVICE: usize = 32;

struct ReadRequest {
    id: u64,
    position: ChunkPos,
    light: Option<SavedLightConfiguration>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct SavedLightConfiguration {
    bounds: LightBounds,
    has_sky: bool,
}

struct SavedLightBinding {
    identity: Arc<()>,
    configuration: SavedLightConfiguration,
    submitted: BTreeSet<ChunkPos>,
}

struct SavedFullSource {
    fingerprint: [u8; 32],
    document: Arc<nbt::NamedTag>,
    structures: Option<Arc<LoadedStructureStarts>>,
}

struct PreparedFullSource {
    fingerprint: [u8; 32],
    chunk: Arc<LoadedChunk>,
    poi: SavedPoiData,
    structures: Option<Arc<LoadedStructureStarts>>,
    light_events: Option<Vec<QueuedLightEvent>>,
}

enum ReadResult {
    Full(PreparedFullSource),
    Busy,
    Failed(String),
}

struct ReadReply {
    id: u64,
    result: ReadResult,
}

enum PendingState {
    Unsent,
    Reading,
    ReadComplete(PreparedFullSource),
    StructureReady { starts: Arc<LoadedStructureStarts> },
    Failed(String),
}

struct PendingRead {
    started: StartedGenerationStage,
    state: PendingState,
}

struct CompletedRead {
    started: StartedGenerationStage,
    source: SavedFullSource,
}

/// One reader is tied to a world revision, dimension and holder coordinator.
/// It must outlive its running tasks; dropping it does not complete them.
pub struct SavedGenerationWorker {
    identity: GenerationTaskWorkerIdentity,
    owner: LoadingHoldersOwner,
    session_identity: Arc<()>,
    stamp: WorldReadStamp,
    dimension: DimensionId,
    sender: Option<SyncSender<ReadRequest>>,
    replies: Receiver<ReadReply>,
    stopped: Arc<AtomicBool>,
    pending: BTreeMap<u64, PendingRead>,
    pending_order: VecDeque<u64>,
    completed: BTreeMap<ChunkPos, CompletedRead>,
    completed_order: VecDeque<ChunkPos>,
    ready_light_order: VecDeque<u64>,
    light: Option<SavedLightBinding>,
    next_id: u64,
    failed: bool,
    structures_enabled: bool,
}

impl SavedGenerationWorker {
    /// Open region files on the background thread, never the event loop.
    pub fn start(
        world_dir: PathBuf,
        dimension: DimensionId,
        guard: WorldSessionGuard,
        session: &LoadedSession,
        holders: &LoadingHolders,
    ) -> Result<Self> {
        Self::start_inner(world_dir, dimension, guard, session, holders, None)
    }

    /// Restore supported structure starts on the reader thread from the same
    /// immutable packs that initialized the live session.
    pub fn start_with_structures(
        world_dir: PathBuf,
        dimension: DimensionId,
        guard: WorldSessionGuard,
        session: &LoadedSession,
        holders: &LoadingHolders,
        resources: SavedStructureResources,
    ) -> Result<Self> {
        session.verify_save_data_packs(&resources.packs, &resources.selection, &guard)?;
        Self::start_inner(
            world_dir,
            dimension,
            guard,
            session,
            holders,
            Some(resources),
        )
    }

    fn start_inner(
        world_dir: PathBuf,
        dimension: DimensionId,
        guard: WorldSessionGuard,
        session: &LoadedSession,
        holders: &LoadingHolders,
        resources: Option<SavedStructureResources>,
    ) -> Result<Self> {
        let stamp = guard.read_stamp()?;
        session.validate_saved_holder_world(&stamp, &dimension)?;
        let structures_enabled = resources.is_some();
        let (sender, requests) = mpsc::sync_channel::<ReadRequest>(READER_QUEUE);
        let (reply_sender, replies) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = Arc::clone(&stopped);
        let thread_stamp = stamp.clone();
        let thread_dimension = dimension.clone();
        thread::Builder::new()
            .name("saved-generation-reader".into())
            .spawn(move || {
                let mut reader = None;
                let mut structure_loader = resources.map(|inputs| {
                    SavedStructureLoader::open(inputs).map_err(|error| format!("{error:#}"))
                });
                while let Ok(request) = requests.recv() {
                    if thread_stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let result = read_full_source(
                        &mut reader,
                        &world_dir,
                        &thread_dimension,
                        &guard,
                        &thread_stamp,
                        structure_loader.as_mut(),
                        request.position,
                        request.light,
                    );
                    if thread_stopped.load(Ordering::Acquire)
                        || reply_sender
                            .send(ReadReply {
                                id: request.id,
                                result,
                            })
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .context("cannot start saved generation reader")?;
        Ok(Self {
            identity: GenerationTaskWorkerIdentity::default(),
            owner: holders.owner(),
            session_identity: Arc::clone(session.generation_session_identity()),
            stamp,
            dimension,
            sender: Some(sender),
            replies,
            stopped,
            pending: BTreeMap::new(),
            pending_order: VecDeque::new(),
            completed: BTreeMap::new(),
            completed_order: VecDeque::new(),
            ready_light_order: VecDeque::new(),
            light: None,
            next_id: 0,
            failed: false,
            structures_enabled,
        })
    }

    fn validate(&self, holders: &LoadingHolders, session: &LoadedSession) -> Result<()> {
        ensure!(!self.failed, "saved generation reader has failed");
        ensure!(
            self.sender.is_some() && !self.stopped.load(Ordering::Acquire),
            "saved generation reader is closed"
        );
        ensure!(
            holders.belongs_to_owner(&self.owner),
            "saved generation reader belongs to another holder coordinator"
        );
        ensure!(
            Arc::ptr_eq(
                &self.session_identity,
                session.generation_session_identity()
            ),
            "saved generation reader belongs to another live session"
        );
        session.validate_saved_holder_world(&self.stamp, &self.dimension)?;
        if let Some(light) = &self.light {
            let (bounds, has_sky) = session.saved_holder_light_configuration()?;
            ensure!(
                light.configuration == (SavedLightConfiguration { bounds, has_sky }),
                "saved holder light configuration changed"
            );
        }
        Ok(())
    }

    /// Route this reader's saved light calls through a fresh session engine.
    /// Bind before any read or terrain attachment, then use `service_with_light`
    /// for every service call. The owner must route all other light operations
    /// through that same engine; this reader cannot observe unrelated session
    /// loads. A re-read requires the owner to submit its observed unload with
    /// `submit_saved_light_unload` first. POI and later light stages remain
    /// separate; this does not authorize playable or saved chunks.
    pub fn bind_saved_light<T>(
        &mut self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        dispatchers: &HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
    ) -> Result<()> {
        self.validate(holders, session)?;
        ensure!(
            self.light.is_none()
                && self.next_id == 0
                && self.pending.is_empty()
                && self.completed.is_empty(),
            "saved light reader must bind before starting any read"
        );
        let (bounds, has_sky) = session.fresh_saved_holder_light_configuration()?;
        let identity = executor.bind_saved_reader(holders, dispatchers, has_sky, &self.stamp)?;
        self.light = Some(SavedLightBinding {
            identity,
            configuration: SavedLightConfiguration { bounds, has_sky },
            submitted: BTreeSet::new(),
        });
        Ok(())
    }

    /// Inspect a parsed disk result before it is attached to the session.
    /// POI `Unavailable` is distinct from a genuinely absent POI entry. The
    /// result does not complete EMPTY or establish that POI/light work ran.
    /// Cloned inputs must be revalidated with a current lease before use.
    /// Keep the callback short because it holds the world attachment lease.
    pub fn with_ready_saved_chunk<R>(
        &self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        position: ChunkPos,
        inspect: impl FnOnce(&Arc<LoadedChunk>, &SavedPoiData) -> R,
    ) -> Result<Option<R>> {
        self.validate(holders, session)?;
        let stamp = self.stamp.clone();
        let _lease = stamp.lock_current()?;
        let mut sources = self.pending.values().filter_map(|pending| {
            if pending.started.position() != position
                || !holders.owns_running_generation_stage(&pending.started)
            {
                return None;
            }
            match &pending.state {
                PendingState::ReadComplete(source) if source.light_events.is_none() => Some(source),
                _ => None,
            }
        });
        let Some(source) = sources.next() else {
            return Ok(None);
        };
        ensure!(
            sources.next().is_none(),
            "multiple ready reads for one holder"
        );
        if !session.saved_holder_source_compatible(
            &self.stamp,
            &self.dimension,
            position,
            source.fingerprint,
        )? {
            return Ok(None);
        }
        Ok(Some(inspect(&source.chunk, &source.poi)))
    }

    /// Inspect the original saved document only while its holder, session and
    /// world revision still match. It is not a snapshot of later live edits.
    /// Keep the callback short; long parsing should capture its own inputs and
    /// revalidate before applying any result to the live world.
    pub fn with_completed_saved_source<R>(
        &self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        position: ChunkPos,
        inspect: impl FnOnce(&nbt::NamedTag) -> R,
    ) -> Result<Option<R>> {
        self.validate(holders, session)?;
        let stamp = self.stamp.clone();
        let _lease = stamp.lock_current()?;
        let Some(entry) = self.completed.get(&position) else {
            return Ok(None);
        };
        if !holders.owns_completed_generation_stage(&entry.started) {
            return Ok(None);
        }
        ensure!(
            session.saved_full_chunk_attached(
                &self.stamp,
                &self.dimension,
                position,
                entry.source.fingerprint,
            )?,
            "saved EMPTY chunk is no longer attached at {position:?}"
        );
        Ok(Some(inspect(&entry.source.document)))
    }

    /// Scan a completed saved chunk with the same registry used by its world.
    /// `None` means this worker has no current completed source at the holder.
    pub fn scan_completed_saved_starts(
        &self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        position: ChunkPos,
        registry: &BTreeSet<ResourceId>,
    ) -> Result<Option<StructureStorageScan>> {
        let scanned = self
            .with_completed_saved_source(holders, session, position, |document| {
                scan_saved_starts(document, registry)
            })?
            .transpose()?;
        Ok(scanned.map(|starts| match starts {
            Some(starts) => StructureStorageScan::Starts(starts),
            None => StructureStorageScan::NoStarts,
        }))
    }

    /// Drive any task through EMPTY and stop at the next layer. Later stages
    /// need their own real load and generation operations.
    pub fn poll_through_empty(
        &mut self,
        task: &mut GenerationTaskRunner,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        budget: usize,
    ) -> Result<GenerationTaskPoll> {
        self.poll_through_saved(task, holders, session, budget, GenerationStage::Empty)
    }

    /// Advance saved FULL chunks through STRUCTURE_STARTS. The successful
    /// stage enqueues its cache notification on the shared main executor;
    /// the caller must deliver that event separately in executor order.
    pub fn poll_through_structure_starts(
        &mut self,
        task: &mut GenerationTaskRunner,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        budget: usize,
    ) -> Result<GenerationTaskPoll> {
        self.poll_through_saved(
            task,
            holders,
            session,
            budget,
            GenerationStage::StructureStarts,
        )
    }

    /// Pass already-saved FULL chunks through their reference, biome, terrain
    /// and feature loading steps. Stop before the real light-engine work.
    pub fn poll_through_saved_features(
        &mut self,
        task: &mut GenerationTaskRunner,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        budget: usize,
    ) -> Result<GenerationTaskPoll> {
        self.poll_through_saved(task, holders, session, budget, GenerationStage::Features)
    }

    fn poll_through_saved(
        &mut self,
        task: &mut GenerationTaskRunner,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        budget: usize,
        limit: GenerationStage,
    ) -> Result<GenerationTaskPoll> {
        self.validate(holders, session)?;
        ensure!(
            limit == GenerationStage::Empty || self.structures_enabled,
            "saved structure loading is not configured"
        );
        let stamp = self.stamp.clone();
        let _lease = stamp.lock_current()?;
        let budget = budget.min(MAX_PENDING.saturating_sub(self.pending.len()));
        task.poll_through(
            holders,
            &mut WorkerView {
                worker: self,
                session,
                limit,
            },
            budget,
            limit,
        )
    }

    /// Progress bounded disk replies and requests without waiting for I/O.
    /// Session attachment and FULL/ticking publication remain separate.
    pub fn service(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        budget: usize,
    ) -> Result<usize> {
        ensure!(
            self.light.is_none(),
            "saved light reader requires service_with_light"
        );
        self.service_inner::<()>(holders, session, None, budget)
    }

    /// Submit saved-light calls in actual reader reply order before exposing a
    /// decoded chunk. Dispatcher execution and light drains remain separate.
    pub fn service_with_light<T>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        dispatchers: &mut HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        budget: usize,
    ) -> Result<usize> {
        let binding = self
            .light
            .as_ref()
            .context("saved light reader is not bound")?;
        if let Err(error) = executor.validate_saved_reader(holders, dispatchers, &binding.identity)
        {
            if !self.stamp.is_current() {
                self.invalidate_light(holders, executor);
            }
            return Err(error);
        }
        let result = self.service_inner(
            holders,
            session,
            Some((dispatchers, &mut *executor)),
            budget,
        );
        if result.is_err() && !self.stamp.is_current() {
            self.invalidate_light(holders, executor);
        }
        result
    }

    /// Submit Java's single fixed-priority unload runnable after the live
    /// session and its holder have actually released this chunk. The owner
    /// must call this at the observed unload position in the same light task
    /// stream, including operations from neighboring chunks. A later saved
    /// re-read may be submitted before this task executes; actual dispatch
    /// order, including holder reprioritization, remains the dispatcher's job.
    pub fn submit_saved_light_unload<T>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        dispatchers: &mut HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        position: ChunkPos,
    ) -> Result<()> {
        let validation = self.validate(holders, session).and_then(|()| {
            let light = self
                .light
                .as_ref()
                .context("saved light reader is not bound")?;
            executor.validate_saved_reader(holders, dispatchers, &light.identity)
        });
        if let Err(error) = validation {
            if !self.stamp.is_current() {
                self.invalidate_light(holders, executor);
            }
            return Err(error);
        }

        let stamp = self.stamp.clone();
        let lease = stamp.lock_current();
        let _lease = match lease {
            Ok(lease) => lease,
            Err(error) => {
                self.invalidate_light(holders, executor);
                return Err(error);
            }
        };
        let prepared = (|| -> Result<Vec<QueuedLightEvent>> {
            let light = self.light.as_ref().expect("light was validated");
            ensure!(
                light.submitted.contains(&position),
                "saved light was not loaded"
            );
            ensure!(
                !self
                    .pending
                    .values()
                    .any(|pending| pending.started.position() == position),
                "saved light read is still pending"
            );
            ensure!(
                holders.saved_light_holder_retired(position)?,
                "saved light holder has not been retired"
            );
            ensure!(
                session.saved_holder_light_unloaded(&stamp, &self.dimension, position)?,
                "saved light chunk or its pending changes are still present"
            );
            QueuedSectionLightTracker::unload_events(position, light.configuration.bounds)
                .context("saved light unload coordinates are unsupported")
        })();
        let events = match prepared {
            Ok(events) => events,
            Err(error) => {
                if !stamp.is_current() {
                    self.invalidate_light(holders, executor);
                }
                return Err(error);
            }
        };
        let result =
            dispatchers.submit_light_fixed(holders, position, 0, LightQueueTask::PreUpdate(events));
        if let Err(error) = result {
            self.invalidate_light(holders, executor);
            return Err(error);
        }
        if !stamp.is_current() {
            self.invalidate_light(holders, executor);
            anyhow::bail!("saved light world changed");
        }
        self.light
            .as_mut()
            .expect("light was validated")
            .submitted
            .remove(&position);
        Ok(())
    }

    fn invalidate_light(
        &mut self,
        holders: &mut LoadingHolders,
        executor: &mut HolderLightExecutor,
    ) {
        if holders.belongs_to_owner(&self.owner) {
            for pending in self.pending.values() {
                let _ = holders.fail_generation_stage(&pending.started);
            }
            holders.fail_status_tracking();
        }
        if self
            .light
            .as_ref()
            .is_some_and(|light| executor.belongs_to_saved_reader(&light.identity))
        {
            executor.invalidate();
        }
        self.failed = true;
    }

    fn submit_ready_light<T>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        dispatchers: &mut HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        budget: usize,
    ) -> Result<()> {
        for _ in 0..budget {
            let Some(&id) = self.ready_light_order.front() else {
                break;
            };
            let result = (|| -> Result<bool> {
                let pending = self
                    .pending
                    .get_mut(&id)
                    .context("saved light read is missing")?;
                ensure!(
                    holders.owns_running_generation_stage(&pending.started),
                    "saved light read no longer belongs to its holder"
                );
                let PendingState::ReadComplete(source) = &mut pending.state else {
                    anyhow::bail!("saved light read is not ready")
                };
                let position = pending.started.position();
                ensure!(
                    !self
                        .light
                        .as_ref()
                        .expect("light is bound")
                        .submitted
                        .contains(&position),
                    "saved light re-read requires an observed chunk unload"
                );
                ensure!(
                    !session.has_resident_or_parked_chunk(position),
                    "saved chunk attached before its light calls were submitted"
                );
                if !session.saved_holder_source_compatible(
                    &self.stamp,
                    &self.dimension,
                    position,
                    source.fingerprint,
                )? {
                    return Ok(false);
                }
                executor.cover_chunk_halo(holders, dispatchers, position)?;
                let events = source
                    .light_events
                    .take()
                    .context("saved light events are missing")?;
                for event in events {
                    dispatchers.submit_light_fixed(
                        holders,
                        position,
                        0,
                        LightQueueTask::PreEvent(event),
                    )?;
                }
                ensure!(self.stamp.is_current(), "saved light world changed");
                self.light
                    .as_mut()
                    .expect("light is bound")
                    .submitted
                    .insert(position);
                Ok(true)
            })();
            match result {
                Ok(true) => {
                    self.ready_light_order.pop_front();
                }
                Ok(false) => break,
                Err(error) => {
                    self.invalidate_light(holders, executor);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn service_inner<T>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        mut light: Option<(&mut HolderTaskDispatchers<T>, &mut HolderLightExecutor)>,
        budget: usize,
    ) -> Result<usize> {
        self.validate(holders, session)?;
        for _ in 0..budget {
            let reply = match self.replies.try_recv() {
                Ok(reply) => reply,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if let Some((_, executor)) = light.as_mut() {
                        self.invalidate_light(holders, executor);
                    } else {
                        self.failed = true;
                    }
                    anyhow::bail!("saved generation reader stopped unexpectedly")
                }
            };
            let pending = self
                .pending
                .get_mut(&reply.id)
                .context("unknown saved generation reply")?;
            ensure!(
                matches!(pending.state, PendingState::Reading),
                "saved generation read completed twice"
            );
            pending.state = match reply.result {
                ReadResult::Full(source) => {
                    ensure!(
                        source.light_events.is_some() == self.light.is_some(),
                        "saved light read configuration differs"
                    );
                    if source.light_events.is_some() {
                        self.ready_light_order.push_back(reply.id);
                    }
                    PendingState::ReadComplete(source)
                }
                ReadResult::Busy => PendingState::Unsent,
                ReadResult::Failed(error) => PendingState::Failed(error),
            };
        }

        let stamp = self.stamp.clone();
        let _lease = stamp.lock_current()?;
        if let Some((dispatchers, executor)) = light.as_mut() {
            self.submit_ready_light(holders, session, dispatchers, executor, budget)?;
        }
        let mut finished = 0;
        let mut queue_full = false;
        for _ in 0..budget.min(self.pending_order.len()) {
            let id = self.pending_order.pop_front().expect("pending id exists");
            let mut pending = self.pending.remove(&id).expect("pending read exists");
            let result = match &pending.state {
                PendingState::ReadComplete(source) if source.light_events.is_none() => session
                    .saved_full_chunk_attached(
                        &self.stamp,
                        &self.dimension,
                        pending.started.position(),
                        source.fingerprint,
                    )
                    .and_then(|attached| {
                        if attached {
                            holders.finish_generation_stage(
                                &pending.started,
                                GenerationFutureResult::ImposterProtoChunk,
                            )?;
                        }
                        Ok(attached)
                    }),
                PendingState::StructureReady { starts } => {
                    // The chunk and its source were validated when this stage
                    // started. Like Java's task, the retained starts must finish
                    // even if the live chunk is subsequently unloaded.
                    if !holders.can_queue_structure_load() {
                        Ok(false)
                    } else {
                        holders
                            .queue_structure_load(&self.session_identity, Arc::clone(starts))
                            .and_then(|_| {
                                holders.finish_generation_stage(
                                    &pending.started,
                                    GenerationFutureResult::ImposterProtoChunk,
                                )
                            })
                            .map(|()| true)
                    }
                }
                PendingState::Failed(error) => {
                    let error = anyhow::anyhow!(
                        "saved EMPTY read failed at {:?}: {error}",
                        pending.started.position()
                    );
                    holders
                        .fail_generation_stage(&pending.started)
                        .and(Err(error))
                }
                PendingState::Unsent if !queue_full => {
                    let request = ReadRequest {
                        id,
                        position: pending.started.position(),
                        light: self.light.as_ref().map(|binding| binding.configuration),
                    };
                    match self
                        .sender
                        .as_ref()
                        .expect("reader is open")
                        .try_send(request)
                    {
                        Ok(()) => pending.state = PendingState::Reading,
                        Err(TrySendError::Full(_)) => queue_full = true,
                        Err(TrySendError::Disconnected(_)) => {
                            self.pending.insert(id, pending);
                            self.pending_order.push_front(id);
                            anyhow::bail!("saved generation reader stopped unexpectedly")
                        }
                    }
                    Ok(false)
                }
                _ => Ok(false),
            };
            match result {
                Ok(true) => {
                    if let PendingState::ReadComplete(source) = pending.state {
                        let position = pending.started.position();
                        if self
                            .completed
                            .insert(
                                position,
                                CompletedRead {
                                    started: pending.started,
                                    source: SavedFullSource {
                                        fingerprint: source.fingerprint,
                                        document: Arc::clone(&source.chunk.document),
                                        structures: source.structures,
                                    },
                                },
                            )
                            .is_none()
                        {
                            self.completed_order.push_back(position);
                        }
                    }
                    finished += 1;
                }
                Ok(false) => {
                    self.pending.insert(id, pending);
                    self.pending_order.push_back(id);
                }
                Err(error) => {
                    let _ = holders.fail_generation_stage(&pending.started);
                    self.pending.insert(id, pending);
                    self.pending_order.push_front(id);
                    if let Some((_, executor)) = light.as_mut() {
                        self.invalidate_light(holders, executor);
                    } else {
                        self.failed = true;
                    }
                    return Err(error);
                }
            }
        }
        for _ in 0..REAP_PER_SERVICE.min(self.completed_order.len()) {
            let position = self
                .completed_order
                .pop_front()
                .expect("completed position exists");
            let entry = self
                .completed
                .get(&position)
                .expect("completed read exists");
            if holders.owns_completed_generation_stage(&entry.started) {
                self.completed_order.push_back(position);
            } else {
                self.completed.remove(&position);
            }
        }
        Ok(finished)
    }
}

impl Drop for SavedGenerationWorker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.sender.take();
    }
}

struct WorkerView<'a> {
    worker: &'a mut SavedGenerationWorker,
    session: &'a LoadedSession,
    limit: GenerationStage,
}

impl GenerationTaskWorker for WorkerView<'_> {
    fn identity(&self) -> &GenerationTaskWorkerIdentity {
        &self.worker.identity
    }

    fn validate(&self, holders: &LoadingHolders) -> Result<()> {
        self.worker.validate(holders, self.session)
    }

    fn persisted_status(
        &mut self,
        holders: &LoadingHolders,
        position: ChunkPos,
    ) -> Result<Option<GenerationStage>> {
        if let Some(entry) = self.worker.completed.get(&position) {
            if holders.owns_completed_generation_stage(&entry.started) {
                ensure!(
                    self.session.saved_full_chunk_attached(
                        &self.worker.stamp,
                        &self.worker.dimension,
                        position,
                        entry.source.fingerprint,
                    )?,
                    "saved EMPTY chunk is no longer attached at {position:?}"
                );
                return Ok(Some(GenerationStage::Full));
            }
        }
        ensure!(
            !holders.generation_stage_succeeded(position, GenerationStage::Empty),
            "completed EMPTY chunk belongs to another worker"
        );
        Ok(None)
    }

    fn start(
        &mut self,
        started: StartedGenerationStage,
        mode: GenerationStepMode,
    ) -> std::result::Result<GenerationDispatch, GenerationDispatchError> {
        if mode == GenerationStepMode::Loading
            && started.stage() <= self.limit
            && matches!(
                started.stage(),
                GenerationStage::StructureReferences
                    | GenerationStage::Biomes
                    | GenerationStage::Terrain
                    | GenerationStage::Features
            )
        {
            let present = self
                .worker
                .completed
                .get(&started.position())
                .is_some_and(|entry| entry.source.structures.is_some());
            return if present {
                Ok(GenerationDispatch::Complete(
                    started,
                    GenerationFutureResult::ImposterProtoChunk,
                ))
            } else {
                Err(GenerationDispatchError {
                    started,
                    error: anyhow::anyhow!("saved chunk is not retained for loading"),
                })
            };
        }
        let state = if mode != GenerationStepMode::Loading {
            Err(anyhow::anyhow!("saved stage requires generation"))
        } else if started.stage() > self.limit {
            Err(anyhow::anyhow!("saved stage exceeds the worker limit"))
        } else if self.worker.pending.len() >= MAX_PENDING {
            Err(anyhow::anyhow!("saved generation queue is full"))
        } else if self.worker.next_id == u64::MAX {
            Err(anyhow::anyhow!(
                "saved generation request identity exhausted"
            ))
        } else {
            match started.stage() {
                GenerationStage::Empty => Ok(PendingState::Unsent),
                GenerationStage::StructureStarts => self
                    .worker
                    .completed
                    .get(&started.position())
                    .and_then(|entry| {
                        entry.source.structures.as_ref().map(|starts| {
                            PendingState::StructureReady {
                                starts: Arc::clone(starts),
                            }
                        })
                    })
                    .context("saved structure starts are not restored"),
                _ => Err(anyhow::anyhow!("saved stage is not supported")),
            }
        };
        let state = match state {
            Ok(state) => state,
            Err(error) => return Err(GenerationDispatchError { started, error }),
        };
        let id = self.worker.next_id;
        self.worker.next_id += 1;
        self.worker
            .pending
            .insert(id, PendingRead { started, state });
        self.worker.pending_order.push_back(id);
        Ok(GenerationDispatch::Pending)
    }
}

fn read_full_source(
    reader: &mut Option<WorldReader>,
    world_dir: &std::path::Path,
    dimension: &DimensionId,
    guard: &WorldSessionGuard,
    stamp: &WorldReadStamp,
    structure_loader: Option<&mut std::result::Result<SavedStructureLoader, String>>,
    position: ChunkPos,
    light: Option<SavedLightConfiguration>,
) -> ReadResult {
    let mut read = || -> Result<PreparedFullSource> {
        ensure!(stamp.is_current(), "saved generation world changed");
        if reader.is_none() {
            *reader = Some(WorldReader::open_with_session(
                world_dir,
                dimension.clone(),
                guard.clone(),
            )?);
        }
        let read = reader
            .as_mut()
            .expect("reader was opened")
            .read_chunk_with_poi(position.x, position.z)?
            .context("missing chunk requires generation")?;
        let chunk = Arc::new(read.terrain);
        let poi = match read.poi {
            Ok(Some(poi)) => SavedPoiData::Present(Arc::new(poi)),
            Ok(None) => SavedPoiData::Missing,
            Err(error) if error.is::<WorldIoBusy>() => return Err(error),
            Err(_) => SavedPoiData::Unavailable,
        };
        ensure!(
            chunk.position.x == position.x && chunk.position.z == position.z,
            "saved chunk position differs"
        );
        ensure!(
            chunk.data_version == TARGET_DATA_VERSION,
            "unsupported saved chunk data version"
        );
        ensure!(chunk.is_full(), "incomplete chunk requires generation");
        let source = nbt::fingerprint(&chunk.document)?;
        let structures = match structure_loader {
            Some(Ok(loader)) => Some(loader.load(position, &chunk.document)?),
            Some(Err(error)) => anyhow::bail!("cannot restore structure resources: {error}"),
            None => None,
        };
        let light_events = light
            .map(|config| chunk.saved_light_events(config.bounds, config.has_sky))
            .transpose()?;
        ensure!(stamp.is_current(), "saved generation world changed");
        Ok(PreparedFullSource {
            fingerprint: source,
            chunk,
            poi,
            structures,
            light_events,
        })
    };
    match read() {
        Ok(source) => ReadResult::Full(source),
        Err(error) if error.is::<WorldIoBusy>() => ReadResult::Busy,
        Err(error) => {
            *reader = None;
            ReadResult::Failed(format!("{error:#}"))
        }
    }
}

#[cfg(test)]
#[path = "saved_generation_worker_tests.rs"]
mod tests;
