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
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender, TryRecvError, TrySendError},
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
    generation_light::{
        DeferredLightId, DeferredLightInitialization, DispatchedLightTask, LightCheckInputs,
        LightQueueTask, LightQueueView, QueuedLightEvent, QueuedSectionLightTracker,
        VisibleLightSnapshot,
    },
    loaded::{ChunkPos, World},
};

pub use crate::saved_structure_loader::SavedStructureResources;

use crate::{
    accessible_chunk::GenerationFutureResult,
    generation_task::{
        GenerationDispatch, GenerationDispatchError, GenerationStepMode, GenerationTaskPoll,
        GenerationTaskRunner, GenerationTaskWorker, GenerationTaskWorkerIdentity,
    },
    loaded::{
        LoadedSession, SavedHolderLightChange, SavedHolderLightInput, SavedPoiData,
        UnchangedSavedHolderLight,
    },
    loading_holders::{
        HolderLightExecutor, HolderLightHooks, HolderTaskDispatchers, LoadingHolders,
        LoadingHoldersOwner, StartedGenerationStage,
    },
    saved_structure_loader::SavedStructureLoader,
    structure_check::{StructureStorageScan, scan_saved_starts},
    ticking_preparation::LoadedStructureStarts,
    worldgen::schedule::GenerationStage,
};

const READER_QUEUE: usize = 8;
const LIGHT_PREPARATION_QUEUE: usize = 8;
const LIGHT_PREPARATION_WORKERS: usize = 2;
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
    published: Option<SavedPublishedLight>,
}

struct SavedPublishedLight {
    world: World,
    light: VisibleLightSnapshot,
    bounds: LightBounds,
}

struct SavedFullSource {
    fingerprint: [u8; 32],
    document: Arc<nbt::NamedTag>,
    structures: Option<Arc<LoadedStructureStarts>>,
    light_initialization: Option<CompletedSavedLight>,
    chunk_light: Option<CompletedSavedChunkLight>,
}

struct CompletedSavedLight {
    started: StartedGenerationStage,
    input: Arc<SavedHolderLightInput>,
    sky_sources: Option<Arc<[i32; 256]>>,
}

struct CompletedSavedChunkLight {
    started: StartedGenerationStage,
    input: Arc<SavedHolderLightInput>,
    initially_lighted: bool,
}

struct PendingSavedLight {
    input: Arc<SavedHolderLightInput>,
    preparing: bool,
    sections: Option<Vec<QueuedLightEvent>>,
    submitted: bool,
    pre_done: bool,
    post_done: bool,
    sky_sources: Option<Option<Arc<[i32; 256]>>>,
}

struct PendingSavedChunkLight {
    input: Arc<SavedHolderLightInput>,
    initially_lighted: bool,
    submitted: bool,
    pre_done: bool,
    post_done: bool,
}

struct SavedLightRebases {
    pending: Vec<(u64, Arc<SavedHolderLightInput>)>,
    completed: Vec<(ChunkPos, Arc<SavedHolderLightInput>)>,
    completed_chunk_light: Vec<(ChunkPos, Arc<SavedHolderLightInput>)>,
}

struct PrepareLightRequest {
    id: u64,
    input: Arc<SavedHolderLightInput>,
}

struct PreparedLight {
    sections: Vec<QueuedLightEvent>,
    sky_sources: Option<Arc<[i32; 256]>>,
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

enum WorkerResult {
    Read(ReadResult),
    Light(std::result::Result<PreparedLight, String>),
}

struct WorkerReply {
    id: u64,
    result: WorkerResult,
}

enum PendingState {
    Unsent,
    Reading,
    ReadComplete(PreparedFullSource),
    StructureReady { starts: Arc<LoadedStructureStarts> },
    InitializeLight(PendingSavedLight),
    Light(PendingSavedChunkLight),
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
    light_sender: Option<SyncSender<PrepareLightRequest>>,
    replies: Receiver<WorkerReply>,
    reply_sender: Sender<WorkerReply>,
    reader_alive: Receiver<()>,
    light_alive: Vec<Receiver<()>>,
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
        let (reply_sender, replies) = mpsc::channel::<WorkerReply>();
        let reader_replies = reply_sender.clone();
        let (reader_lifetime, reader_alive) = mpsc::channel::<()>();
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = Arc::clone(&stopped);
        let thread_stamp = stamp.clone();
        let thread_dimension = dimension.clone();
        thread::Builder::new()
            .name("saved-generation-reader".into())
            .spawn(move || {
                let _lifetime = reader_lifetime;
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
                        || reader_replies
                            .send(WorkerReply {
                                id: request.id,
                                result: WorkerResult::Read(result),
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
            light_sender: None,
            replies,
            reply_sender,
            reader_alive,
            light_alive: Vec::new(),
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
        dispatchers: &mut HolderTaskDispatchers<T>,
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
        let (light_sender, light_alive) =
            start_light_preparation(&self.stamp, &self.stopped, &self.reply_sender)?;
        let identity = executor.bind_saved_reader(holders, dispatchers, has_sky, &self.stamp)?;
        self.light_sender = Some(light_sender);
        self.light_alive = light_alive;
        self.light = Some(SavedLightBinding {
            identity,
            configuration: SavedLightConfiguration { bounds, has_sky },
            submitted: BTreeSet::new(),
            published: None,
        });
        Ok(())
    }

    /// Check that saved-light work was submitted and executed through this
    /// reader without altered dispatched tasks. This does not establish that
    /// every required session event was supplied or authorize a world save.
    pub fn validate_saved_light_routing<T>(
        &self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        dispatchers: &HolderTaskDispatchers<T>,
        executor: &HolderLightExecutor,
    ) -> Result<()> {
        self.validate(holders, session)?;
        let light = self
            .light
            .as_ref()
            .context("saved light reader is not bound")?;
        executor.validate_saved_light_routing(holders, dispatchers, &light.identity)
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

    /// Inspect the initialized sources after both light tasks have run and
    /// `service_with_light` has retained their result for this same holder.
    /// The callback holds the world read lease: keep it short and do not start
    /// or wait for a world write. It does not authorize play or a world save.
    pub fn with_completed_saved_light<R>(
        &self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        position: ChunkPos,
        inspect: impl FnOnce(bool, Option<&[i32; 256]>) -> R,
    ) -> Result<Option<R>> {
        self.validate(holders, session)?;
        let stamp = self.stamp.clone();
        let _lease = stamp.lock_current()?;
        let Some(light) = self
            .completed
            .get(&position)
            .and_then(|entry| entry.source.light_initialization.as_ref())
        else {
            return Ok(None);
        };
        if !holders.owns_completed_generation_stage(&light.started) {
            return Ok(None);
        }
        session.verify_saved_holder_light_input(&stamp, &self.dimension, &light.input)?;
        Ok(Some(inspect(
            light.input.is_lighted(),
            light.sky_sources.as_deref(),
        )))
    }

    /// Build an in-memory raw-light draft for an actually completed saved
    /// LIGHT stage. The holder, source, session, dispatcher and executor must
    /// all still match, and no delivered or deferred light work may remain.
    /// This draft does not reconcile blocks, neighbors or sidecars and cannot
    /// itself authorize a world save.
    pub fn draft_completed_saved_chunk_light<T>(
        &self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        dispatchers: &HolderTaskDispatchers<T>,
        executor: &HolderLightExecutor,
        position: ChunkPos,
    ) -> Result<Option<native_persistence::edit::ChunkDraft>> {
        self.validate(holders, session)?;
        let binding = self
            .light
            .as_ref()
            .context("saved light reader is not bound")?;
        let Some(source) = self.completed.get(&position) else {
            return Ok(None);
        };
        let Some(light) = &source.source.chunk_light else {
            return Ok(None);
        };
        if !holders.owns_completed_generation_stage(&source.started)
            || !holders.owns_completed_generation_stage(&light.started)
        {
            return Ok(None);
        }
        ensure!(
            self.pending.is_empty() && self.ready_light_order.is_empty(),
            "saved generation tasks have not settled"
        );
        executor.with_settled_saved_chunk_light(
            holders,
            dispatchers,
            &binding.identity,
            position,
            binding.configuration.bounds,
            |capture| {
                self.validate(holders, session)?;
                ensure!(
                    source.started.same_holder(&light.started),
                    "saved chunk light belongs to another holder"
                );
                session.verify_saved_holder_light_input(
                    &self.stamp,
                    &self.dimension,
                    &light.input,
                )?;
                ensure!(
                    light.input.current_lighted(),
                    "saved chunk light is not complete"
                );
                ensure!(
                    nbt::fingerprint(&source.source.document)? == source.source.fingerprint,
                    "saved chunk light source changed"
                );
                let mut draft = native_persistence::edit::draft_chunk_blocks(
                    &source.source.document,
                    native_persistence::world::ChunkPos {
                        x: position.x,
                        z: position.z,
                    },
                    &[],
                )?;
                draft.stage_copied_chunk_light(capture, true)?;
                Ok(Some(draft))
            },
        )
    }

    /// Establish that every holder-light change can be omitted from this
    /// save because its complete raw NBT is byte-for-byte unchanged. This does
    /// not certify changed light or any other gameplay state.
    pub(crate) fn capture_unchanged_holder_lights<T>(
        &self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        dispatchers: &HolderTaskDispatchers<T>,
        executor: &HolderLightExecutor,
    ) -> Result<BTreeMap<ChunkPos, UnchangedSavedHolderLight>> {
        self.validate(holders, session)?;
        let mut proofs = BTreeMap::new();
        for &position in session.unchanged_holder_light_positions() {
            let source = self
                .completed
                .get(&position)
                .context("saved light source is missing")?;
            let light = source
                .source
                .chunk_light
                .as_ref()
                .context("saved chunk LIGHT has not completed")?;
            let draft = self
                .draft_completed_saved_chunk_light(
                    holders,
                    session,
                    dispatchers,
                    executor,
                    position,
                )?
                .context("saved chunk light no longer belongs to its holder")?;
            ensure!(
                nbt::write(draft.document())? == nbt::write(&source.source.document)?,
                "saved light differs from its original NBT at {position:?}"
            );
            let proof = session.capture_unchanged_holder_light(
                &self.stamp,
                &self.dimension,
                Arc::clone(&light.input),
            )?;
            proofs.insert(position, proof);
        }
        let _lease = self.stamp.lock_current()?;
        self.validate(holders, session)?;
        ensure!(
            self.stamp.is_current(),
            "saved light world changed during verification"
        );
        Ok(proofs)
    }

    /// The decision captured at the beginning of the completed LIGHT stage.
    /// It can differ from the current light-correct flag after the post task.
    pub fn with_completed_saved_chunk_light<R>(
        &self,
        holders: &LoadingHolders,
        session: &LoadedSession,
        position: ChunkPos,
        inspect: impl FnOnce(bool) -> R,
    ) -> Result<Option<R>> {
        self.validate(holders, session)?;
        let stamp = self.stamp.clone();
        let _lease = stamp.lock_current()?;
        let Some(light) = self
            .completed
            .get(&position)
            .and_then(|entry| entry.source.chunk_light.as_ref())
        else {
            return Ok(None);
        };
        if !holders.owns_completed_generation_stage(&light.started) {
            return Ok(None);
        }
        session.verify_saved_holder_light_input(&stamp, &self.dimension, &light.input)?;
        let result = inspect(light.initially_lighted);
        ensure!(
            stamp.is_current(),
            "saved light world changed during inspection"
        );
        Ok(Some(result))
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

    /// Start saved FULL light initialization. Completion belongs to the
    /// actual post-update callback, not to task submission or disk loading.
    /// The engine owner must provide every intervening light operation and
    /// drain only when no unmodeled block checks are pending.
    pub fn poll_through_saved_light(
        &mut self,
        task: &mut GenerationTaskRunner,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        budget: usize,
    ) -> Result<GenerationTaskPoll> {
        ensure!(self.light.is_some(), "saved light reader is not bound");
        self.poll_through_saved(
            task,
            holders,
            session,
            budget,
            GenerationStage::InitializeLight,
        )
    }

    /// Start the saved FULL chunk's actual LIGHT stage. Java clears the
    /// chunk's light-correct flag synchronously when this stage starts; its
    /// future is completed only by the later post-update callback. The owner
    /// must run this stage using the mutable saved-light execution methods.
    pub fn poll_through_saved_chunk_light<T>(
        &mut self,
        task: &mut GenerationTaskRunner,
        holders: &mut LoadingHolders,
        session: &mut LoadedSession,
        dispatchers: &HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        budget: usize,
    ) -> Result<GenerationTaskPoll> {
        self.validate_saved_light_execution(holders, session, dispatchers, executor)?;
        ensure!(
            self.structures_enabled,
            "saved structure loading is not configured"
        );
        let stamp = self.stamp.clone();
        let _lease = match stamp.lock_current() {
            Ok(lease) => lease,
            Err(error) => {
                self.invalidate_light(holders, executor);
                return Err(error);
            }
        };
        let budget = budget.min(MAX_PENDING.saturating_sub(self.pending.len()));
        let result = match executor.view() {
            Some(view) => task.poll_through(
                holders,
                &mut MutableWorkerView {
                    worker: self,
                    session,
                    visible: view.snapshot(),
                },
                budget,
                GenerationStage::Light,
            ),
            None => Err(anyhow::anyhow!("saved light engine is unavailable")),
        };
        if !stamp.is_current() {
            self.invalidate_light(holders, executor);
            anyhow::bail!("saved light world changed");
        }
        result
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

    /// Submit saved-light calls in worker reply order before exposing a
    /// decoded chunk. Initialization inputs are prepared off-thread, then
    /// revalidated at submission and at both actual light-queue phases.
    /// Dispatcher execution and light drains remain separate.
    pub fn service_with_light<T>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        dispatchers: &mut HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        budget: usize,
    ) -> Result<usize> {
        self.validate_saved_light_execution(holders, session, dispatchers, executor)?;
        let result = self.service_inner(
            holders,
            session,
            Some((dispatchers, &mut *executor)),
            budget,
        );
        if result.is_err()
            && (!self.stamp.is_current()
                || self.light.as_ref().is_some_and(|light| {
                    executor.belongs_to_saved_reader(&light.identity)
                        && executor.pending_tasks().is_none()
                }))
        {
            self.invalidate_light(holders, executor);
        }
        result
    }

    /// Deliver one actual light runnable, including any automatic update. The
    /// supplied callback handles unrelated post-update notifications; saved
    /// initialization futures are completed internally in their post phase.
    pub fn run_saved_light_task<T, F>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        dispatchers: &mut HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        task: DispatchedLightTask,
        complete: &mut F,
    ) -> Result<()>
    where
        F: for<'a> FnMut(&mut LoadingHolders, u64, LightQueueView<'a>) -> Result<()>,
    {
        self.validate_saved_light_execution(holders, session, dispatchers, executor)?;
        let reader = Arc::clone(&self.light.as_ref().expect("light is bound").identity);
        let result = {
            let mut hooks = SavedLightHooks {
                worker: self,
                session: SavedLightSession::Shared(session),
                complete,
                source_positions: Vec::new(),
                propagation: None,
            };
            executor.run_saved_task_with_hooks(holders, dispatchers, &reader, task, &mut hooks)
        };
        if result.is_err() && (executor.pending_tasks().is_none() || !self.stamp.is_current()) {
            self.invalidate_light(holders, executor);
        }
        result
    }

    /// Drain at the owner's observed boundary. The session is read only while
    /// deferred inputs are resolved; callbacks must not reenter this engine.
    pub fn run_saved_light_update<T, F>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        dispatchers: &HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        complete: &mut F,
    ) -> Result<usize>
    where
        F: for<'a> FnMut(&mut LoadingHolders, u64, LightQueueView<'a>) -> Result<()>,
    {
        self.validate_saved_light_execution(holders, session, dispatchers, executor)?;
        let reader = Arc::clone(&self.light.as_ref().expect("light is bound").identity);
        let result = {
            let mut hooks = SavedLightHooks {
                worker: self,
                session: SavedLightSession::Shared(session),
                complete,
                source_positions: Vec::new(),
                propagation: None,
            };
            executor.run_saved_update_with_hooks(holders, dispatchers, &reader, &mut hooks)
        };
        if result.is_err() && (executor.pending_tasks().is_none() || !self.stamp.is_current()) {
            self.invalidate_light(holders, executor);
        }
        result
    }

    /// Deliver a runnable while publishing the engine's completed arrays to
    /// the bound session before the runnable's post-update callbacks.
    pub fn run_saved_light_task_mut<T, F>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &mut LoadedSession,
        dispatchers: &mut HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        task: DispatchedLightTask,
        complete: &mut F,
    ) -> Result<()>
    where
        F: for<'a> FnMut(&mut LoadingHolders, u64, LightQueueView<'a>) -> Result<()>,
    {
        self.validate_saved_light_execution(holders, session, dispatchers, executor)?;
        let reader = Arc::clone(&self.light.as_ref().expect("light is bound").identity);
        let result = {
            let mut hooks = SavedLightHooks {
                worker: self,
                session: SavedLightSession::Exclusive(session),
                complete,
                source_positions: Vec::new(),
                propagation: None,
            };
            executor.run_saved_task_with_hooks(holders, dispatchers, &reader, task, &mut hooks)
        };
        if result.is_err() && (executor.pending_tasks().is_none() || !self.stamp.is_current()) {
            self.invalidate_light(holders, executor);
        }
        result
    }

    /// Run one observed update boundary with the same publication and holder
    /// completion order as an automatic 1,000-task update.
    pub fn run_saved_light_update_mut<T, F>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &mut LoadedSession,
        dispatchers: &HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
        complete: &mut F,
    ) -> Result<usize>
    where
        F: for<'a> FnMut(&mut LoadingHolders, u64, LightQueueView<'a>) -> Result<()>,
    {
        self.validate_saved_light_execution(holders, session, dispatchers, executor)?;
        let reader = Arc::clone(&self.light.as_ref().expect("light is bound").identity);
        let result = {
            let mut hooks = SavedLightHooks {
                worker: self,
                session: SavedLightSession::Exclusive(session),
                complete,
                source_positions: Vec::new(),
                propagation: None,
            };
            executor.run_saved_update_with_hooks(holders, dispatchers, &reader, &mut hooks)
        };
        if result.is_err() && (executor.pending_tasks().is_none() || !self.stamp.is_current()) {
            self.invalidate_light(holders, executor);
        }
        result
    }

    fn validate_saved_light_execution<T>(
        &mut self,
        holders: &mut LoadingHolders,
        session: &LoadedSession,
        dispatchers: &HolderTaskDispatchers<T>,
        executor: &mut HolderLightExecutor,
    ) -> Result<()> {
        let result = self.validate(holders, session).and_then(|()| {
            let light = self
                .light
                .as_ref()
                .context("saved light reader is not bound")?;
            executor.validate_saved_reader(holders, dispatchers, &light.identity)
        });
        if result.is_err()
            && (!self.stamp.is_current()
                || self.light.as_ref().is_some_and(|light| {
                    executor.belongs_to_saved_reader(&light.identity)
                        && executor.pending_tasks().is_none()
                }))
        {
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
        let reader = Arc::clone(&self.light.as_ref().expect("light was validated").identity);
        let result = dispatchers.submit_saved_light_fixed(
            holders,
            &reader,
            position,
            0,
            LightQueueTask::PreUpdate(events),
        );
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
        self.light.as_mut().expect("light was validated").published = None;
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
        if let Some(light) = &mut self.light {
            light.published = None;
        }
        self.failed = true;
    }

    /// Validate every retained input affected by a session-owned light change
    /// before the session or the worker changes any of their references.
    fn prepare_light_rebases(
        &self,
        changes: &[SavedHolderLightChange],
    ) -> Result<SavedLightRebases> {
        let changes: BTreeMap<_, _> = changes
            .iter()
            .map(|change| (change.position(), change))
            .collect();
        let mut pending = Vec::new();
        for (&id, entry) in &self.pending {
            let input = match &entry.state {
                PendingState::InitializeLight(light) => &light.input,
                PendingState::Light(light) => &light.input,
                _ => continue,
            };
            if let Some(change) = changes.get(&input.position()) {
                pending.push((id, Arc::new(input.rebase(change)?)));
            }
        }
        let mut completed = Vec::new();
        let mut completed_chunk_light = Vec::new();
        for (&position, entry) in &self.completed {
            if let Some(change) = changes.get(&position) {
                if let Some(light) = &entry.source.light_initialization {
                    completed.push((position, Arc::new(light.input.rebase(change)?)));
                }
                if let Some(light) = &entry.source.chunk_light {
                    completed_chunk_light.push((position, Arc::new(light.input.rebase(change)?)));
                }
            }
        }
        Ok(SavedLightRebases {
            pending,
            completed,
            completed_chunk_light,
        })
    }

    fn apply_light_rebases(&mut self, rebases: SavedLightRebases) {
        for (id, input) in rebases.pending {
            match &mut self
                .pending
                .get_mut(&id)
                .expect("light input was validated")
                .state
            {
                PendingState::InitializeLight(light) => light.input = input,
                PendingState::Light(light) => light.input = input,
                _ => unreachable!("light input was validated"),
            }
        }
        for (position, input) in rebases.completed {
            self.completed
                .get_mut(&position)
                .and_then(|entry| entry.source.light_initialization.as_mut())
                .expect("completed light input was validated")
                .input = input;
        }
        for (position, input) in rebases.completed_chunk_light {
            self.completed
                .get_mut(&position)
                .and_then(|entry| entry.source.chunk_light.as_mut())
                .expect("completed chunk light input was validated")
                .input = input;
        }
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
                let reader = Arc::clone(&self.light.as_ref().expect("light is bound").identity);
                let pending = self
                    .pending
                    .get_mut(&id)
                    .context("saved light read is missing")?;
                ensure!(
                    holders.owns_running_generation_stage(&pending.started),
                    "saved light read no longer belongs to its holder"
                );
                let position = pending.started.position();
                match &mut pending.state {
                    PendingState::ReadComplete(source) => {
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
                        executor.cover_saved_chunk_halo(holders, dispatchers, &reader, position)?;
                        let events = source
                            .light_events
                            .take()
                            .context("saved light events are missing")?;
                        for event in events {
                            dispatchers.submit_saved_light_fixed(
                                holders,
                                &reader,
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
                    }
                    PendingState::InitializeLight(initialization) => {
                        ensure!(
                            !initialization.submitted
                                && !initialization.preparing
                                && initialization.sections.is_some()
                                && initialization.sky_sources.is_some(),
                            "saved light initialization is not prepared"
                        );
                        session.verify_saved_holder_light_input(
                            &self.stamp,
                            &self.dimension,
                            &initialization.input,
                        )?;
                        let request = DeferredLightId::new(Arc::clone(&reader), id);
                        dispatchers.submit_saved_light(
                            holders,
                            &reader,
                            position,
                            LightQueueTask::PreInitialize {
                                request: request.clone(),
                            },
                        )?;
                        dispatchers.submit_saved_light(
                            holders,
                            &reader,
                            position,
                            LightQueueTask::PostInitializeDeferred { request },
                        )?;
                        ensure!(self.stamp.is_current(), "saved light world changed");
                        initialization.submitted = true;
                    }
                    PendingState::Light(light) => {
                        ensure!(!light.submitted, "saved chunk light was submitted twice");
                        session.verify_saved_holder_light_input(
                            &self.stamp,
                            &self.dimension,
                            &light.input,
                        )?;
                        let request = DeferredLightId::new(Arc::clone(&reader), id);
                        dispatchers.submit_saved_light(
                            holders,
                            &reader,
                            position,
                            LightQueueTask::PreLightChunk {
                                request: request.clone(),
                            },
                        )?;
                        dispatchers.submit_saved_light(
                            holders,
                            &reader,
                            position,
                            LightQueueTask::PostLightChunk { request },
                        )?;
                        ensure!(self.stamp.is_current(), "saved light world changed");
                        light.submitted = true;
                    }
                    _ => anyhow::bail!("saved light input is not ready"),
                }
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

    fn try_next_reply(&mut self) -> Result<Option<WorkerReply>> {
        check_worker_alive(&self.reader_alive, "saved generation reader")?;
        for worker in &self.light_alive {
            check_worker_alive(worker, "saved light preparation worker")?;
        }
        match self.replies.try_recv() {
            Ok(reply) => Ok(Some(reply)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => anyhow::bail!("saved workers stopped unexpectedly"),
        }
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
            let reply = match self.try_next_reply() {
                Ok(Some(reply)) => reply,
                Ok(None) => break,
                Err(error) => {
                    if let Some((_, executor)) = light.as_mut() {
                        self.invalidate_light(holders, executor);
                    } else {
                        self.failed = true;
                    }
                    return Err(error);
                }
            };
            let received = (|| -> Result<()> {
                let pending = self
                    .pending
                    .get_mut(&reply.id)
                    .context("unknown saved generation reply")?;
                match reply.result {
                    WorkerResult::Read(result) => {
                        ensure!(
                            matches!(pending.state, PendingState::Reading),
                            "saved generation read completed twice"
                        );
                        pending.state = match result {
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
                    WorkerResult::Light(result) => {
                        let PendingState::InitializeLight(initialization) = &mut pending.state
                        else {
                            anyhow::bail!("saved light preparation belongs to another stage")
                        };
                        ensure!(
                            initialization.preparing
                                && initialization.sections.is_none()
                                && initialization.sky_sources.is_none(),
                            "saved light preparation completed twice"
                        );
                        match result {
                            Ok(prepared) => {
                                initialization.preparing = false;
                                initialization.sections = Some(prepared.sections);
                                initialization.sky_sources = Some(prepared.sky_sources);
                                self.ready_light_order.push_back(reply.id);
                            }
                            Err(error) => {
                                pending.state = PendingState::Failed(format!(
                                    "saved light preparation failed: {error}"
                                ));
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = received {
                if let Some((_, executor)) = light.as_mut() {
                    self.invalidate_light(holders, executor);
                } else {
                    self.failed = true;
                }
                return Err(error);
            }
        }

        let stamp = self.stamp.clone();
        let _lease = stamp.lock_current()?;
        if let Some((dispatchers, executor)) = light.as_mut() {
            self.submit_ready_light(holders, session, dispatchers, executor, budget)?;
        }
        let mut finished = 0;
        let mut queue_full = false;
        let mut light_queue_full = false;
        for _ in 0..budget.min(self.pending_order.len()) {
            let id = self.pending_order.pop_front().expect("pending id exists");
            let mut pending = self.pending.remove(&id).expect("pending read exists");
            let result = match &mut pending.state {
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
                PendingState::InitializeLight(initialization)
                    if initialization.pre_done && initialization.post_done =>
                {
                    (|| -> Result<bool> {
                        ensure!(
                            initialization.sky_sources.is_some(),
                            "saved sky sources are missing"
                        );
                        if holders.owns_completed_generation_stage(&pending.started) {
                            let source = self
                                .completed
                                .get(&pending.started.position())
                                .context("saved light initialization lost its source")?;
                            ensure!(
                                source.source.light_initialization.is_none(),
                                "saved light initialization was retained twice"
                            );
                        }
                        Ok(true)
                    })()
                }
                PendingState::Light(light) if light.pre_done && light.post_done => {
                    (|| -> Result<bool> {
                        if holders.owns_completed_generation_stage(&pending.started) {
                            let source = self
                                .completed
                                .get(&pending.started.position())
                                .context("saved chunk light lost its source")?;
                            ensure!(
                                source.source.chunk_light.is_none(),
                                "saved chunk light was retained twice"
                            );
                        }
                        Ok(true)
                    })()
                }
                PendingState::Failed(error) => {
                    let error = anyhow::anyhow!(
                        "saved generation operation failed at {:?}: {error}",
                        pending.started.position()
                    );
                    holders
                        .fail_generation_stage(&pending.started)
                        .and(Err(error))
                }
                PendingState::InitializeLight(initialization)
                    if !initialization.preparing
                        && !initialization.submitted
                        && initialization.sections.is_none()
                        && !light_queue_full =>
                {
                    (|| -> Result<bool> {
                        ensure!(
                            holders.owns_running_generation_stage(&pending.started),
                            "saved light initialization lost its holder"
                        );
                        session.verify_saved_holder_light_input(
                            &stamp,
                            &self.dimension,
                            &initialization.input,
                        )?;
                        let request = PrepareLightRequest {
                            id,
                            input: Arc::clone(&initialization.input),
                        };
                        match self
                            .light_sender
                            .as_ref()
                            .context("saved light preparation is not configured")?
                            .try_send(request)
                        {
                            Ok(()) => {
                                initialization.preparing = true;
                            }
                            Err(TrySendError::Full(_)) => light_queue_full = true,
                            Err(TrySendError::Disconnected(_)) => {
                                anyhow::bail!("saved light preparation stopped unexpectedly")
                            }
                        }
                        Ok(false)
                    })()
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
                    match pending.state {
                        PendingState::ReadComplete(source) => {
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
                                            light_initialization: None,
                                            chunk_light: None,
                                        },
                                    },
                                )
                                .is_none()
                            {
                                self.completed_order.push_back(position);
                            }
                        }
                        PendingState::InitializeLight(initialization) => {
                            if holders.owns_completed_generation_stage(&pending.started) {
                                let source = self
                                    .completed
                                    .get_mut(&pending.started.position())
                                    .expect("completed saved source was validated");
                                source.source.light_initialization = Some(CompletedSavedLight {
                                    started: pending.started,
                                    input: initialization.input,
                                    sky_sources: initialization
                                        .sky_sources
                                        .expect("saved sky sources were validated"),
                                });
                            }
                        }
                        PendingState::Light(light) => {
                            if holders.owns_completed_generation_stage(&pending.started) {
                                let source = self
                                    .completed
                                    .get_mut(&pending.started.position())
                                    .expect("completed saved source was validated");
                                source.source.chunk_light = Some(CompletedSavedChunkLight {
                                    started: pending.started,
                                    input: light.input,
                                    initially_lighted: light.initially_lighted,
                                });
                            }
                        }
                        _ => {}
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

enum SavedLightSession<'a> {
    Shared(&'a LoadedSession),
    Exclusive(&'a mut LoadedSession),
}

impl SavedLightSession<'_> {
    fn get(&self) -> &LoadedSession {
        match self {
            Self::Shared(session) => session,
            Self::Exclusive(session) => session,
        }
    }

    fn get_mut(&mut self) -> Result<&mut LoadedSession> {
        match self {
            Self::Shared(_) => anyhow::bail!("saved LIGHT requires a mutable session"),
            Self::Exclusive(session) => Ok(session),
        }
    }
}

struct SavedLightPropagation {
    world: World,
    bounds: LightBounds,
    sky_sources: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
}

struct SavedLightHooks<'a, F> {
    worker: &'a mut SavedGenerationWorker,
    session: SavedLightSession<'a>,
    complete: &'a mut F,
    source_positions: Vec<ChunkPos>,
    propagation: Option<SavedLightPropagation>,
}

impl<F> SavedLightHooks<'_, F> {
    /// Every live column receiving this engine's output must have entered
    /// through this saved reader, and retained initialization inputs must
    /// still be attached to their original holders and chunks.
    fn validate_publication_sources(
        &self,
        holders: &LoadingHolders,
        stamp: &WorldReadStamp,
        world: &World,
    ) -> Result<()> {
        let binding = self
            .worker
            .light
            .as_ref()
            .context("saved light reader is not bound")?;
        let mut pending_reads = BTreeMap::new();
        for entry in self.worker.pending.values() {
            let PendingState::ReadComplete(source) = &entry.state else {
                continue;
            };
            if holders.owns_running_generation_stage(&entry.started) {
                let old = pending_reads.insert(entry.started.position(), source.fingerprint);
                ensure!(
                    old.is_none_or(|previous| previous == source.fingerprint),
                    "conflicting saved light sources"
                );
            }
        }
        for &position in world.chunks.keys() {
            ensure!(
                binding.submitted.contains(&position),
                "live chunk light was not observed"
            );
            let completed = self
                .worker
                .completed
                .get(&position)
                .filter(|entry| holders.owns_completed_generation_stage(&entry.started))
                .map(|entry| entry.source.fingerprint);
            let pending = pending_reads.get(&position).copied();
            ensure!(
                completed.zip(pending).is_none_or(|(old, new)| old == new),
                "saved light source changed during attachment"
            );
            let source = completed
                .or(pending)
                .context("saved light source holder is missing")?;
            ensure!(
                self.session.get().saved_full_chunk_attached(
                    stamp,
                    &self.worker.dimension,
                    position,
                    source,
                )?,
                "saved light source chunk changed"
            );
        }
        for entry in self.worker.pending.values() {
            let (input, post_done) = match &entry.state {
                PendingState::InitializeLight(light) => (&light.input, light.post_done),
                PendingState::Light(light) => (&light.input, light.post_done),
                _ => continue,
            };
            if !world.chunks.contains_key(&input.position()) {
                continue;
            }
            ensure!(
                if post_done {
                    holders.owns_completed_generation_stage(&entry.started)
                } else {
                    holders.owns_running_generation_stage(&entry.started)
                },
                "saved light input holder changed"
            );
            self.session.get().verify_saved_holder_light_input(
                stamp,
                &self.worker.dimension,
                input,
            )?;
        }
        for (&position, entry) in &self.worker.completed {
            if !world.chunks.contains_key(&position) {
                continue;
            }
            if let Some(light) = &entry.source.light_initialization {
                ensure!(
                    holders.owns_completed_generation_stage(&light.started),
                    "saved light initialization holder changed"
                );
                self.session.get().verify_saved_holder_light_input(
                    stamp,
                    &self.worker.dimension,
                    &light.input,
                )?;
            }
        }
        Ok(())
    }

    fn pending<'a>(
        &'a mut self,
        holders: &LoadingHolders,
        request: &DeferredLightId,
        stamp: &WorldReadStamp,
    ) -> Result<&'a mut PendingRead> {
        let binding = self
            .worker
            .light
            .as_ref()
            .context("saved light reader is not bound")?;
        ensure!(
            request.belongs_to(&binding.identity),
            "deferred light input belongs to another reader"
        );
        let pending = self
            .worker
            .pending
            .get_mut(&request.sequence())
            .context("saved light initialization is missing")?;
        let PendingState::InitializeLight(initialization) = &pending.state else {
            anyhow::bail!("deferred light input is not an initialization")
        };
        ensure!(
            initialization.submitted
                && initialization.input.position() == pending.started.position()
                && if initialization.post_done {
                    holders.owns_completed_generation_stage(&pending.started)
                } else {
                    holders.owns_running_generation_stage(&pending.started)
                },
            "saved light initialization lost its holder"
        );
        self.session.get().verify_saved_holder_light_input(
            stamp,
            &self.worker.dimension,
            &initialization.input,
        )?;
        Ok(pending)
    }

    fn pending_chunk<'a>(
        &'a mut self,
        holders: &LoadingHolders,
        request: &DeferredLightId,
        stamp: &WorldReadStamp,
    ) -> Result<&'a mut PendingRead> {
        let binding = self
            .worker
            .light
            .as_ref()
            .context("saved light reader is not bound")?;
        ensure!(
            request.belongs_to(&binding.identity),
            "saved chunk light belongs to another reader"
        );
        let pending = self
            .worker
            .pending
            .get_mut(&request.sequence())
            .context("saved chunk light is missing")?;
        let PendingState::Light(light) = &pending.state else {
            anyhow::bail!("deferred light input is not a LIGHT stage")
        };
        ensure!(
            light.submitted
                && light.input.position() == pending.started.position()
                && if light.post_done {
                    holders.owns_completed_generation_stage(&pending.started)
                } else {
                    holders.owns_running_generation_stage(&pending.started)
                },
            "saved chunk light lost its holder"
        );
        self.session.get().verify_saved_holder_light_input(
            stamp,
            &self.worker.dimension,
            &light.input,
        )?;
        Ok(pending)
    }
}

impl<F> HolderLightHooks for SavedLightHooks<'_, F>
where
    F: for<'a> FnMut(&mut LoadingHolders, u64, LightQueueView<'a>) -> Result<()>,
{
    fn published(&mut self, holders: &mut LoadingHolders, view: LightQueueView<'_>) -> Result<()> {
        if matches!(self.session, SavedLightSession::Shared(_)) {
            return Ok(());
        }
        let stamp = self.worker.stamp.clone();
        let _lease = stamp.lock_current()?;
        let previous = self
            .worker
            .light
            .as_ref()
            .and_then(|binding| binding.published.as_ref())
            .map(|published| (&published.world, &published.light, published.bounds));
        let (publication, world) = self.session.get().prepare_saved_holder_light_publication(
            &stamp,
            &self.worker.dimension,
            view.snapshot(),
            previous,
            None,
        )?;
        self.validate_publication_sources(holders, &stamp, &world)?;
        let rebases = self.worker.prepare_light_rebases(publication.changes())?;
        self.session
            .get_mut()?
            .apply_saved_holder_light_publication(&stamp, &self.worker.dimension, publication)?;
        self.worker.apply_light_rebases(rebases);
        ensure!(stamp.is_current(), "saved light world changed");
        let bounds = self.session.get().saved_holder_light_configuration()?.0;
        self.worker
            .light
            .as_mut()
            .context("saved light reader is not bound")?
            .published = Some(SavedPublishedLight {
            world,
            light: view.snapshot().clone(),
            bounds,
        });
        Ok(())
    }

    fn initialize_sections(
        &mut self,
        holders: &mut LoadingHolders,
        request: &DeferredLightId,
    ) -> Result<Vec<QueuedLightEvent>> {
        let stamp = self.worker.stamp.clone();
        let _lease = stamp.lock_current()?;
        let pending = self.pending(holders, request, &stamp)?;
        let PendingState::InitializeLight(initialization) = &mut pending.state else {
            unreachable!()
        };
        ensure!(!initialization.pre_done, "saved light pre-update ran twice");
        let events = initialization
            .sections
            .take()
            .context("saved light sections were not prepared")?;
        ensure!(stamp.is_current(), "saved light world changed");
        initialization.pre_done = true;
        Ok(events)
    }

    fn initialization(
        &mut self,
        holders: &mut LoadingHolders,
        request: &DeferredLightId,
    ) -> Result<DeferredLightInitialization> {
        let stamp = self.worker.stamp.clone();
        let _lease = stamp.lock_current()?;
        let pending = self.pending(holders, request, &stamp)?;
        let PendingState::InitializeLight(initialization) = &mut pending.state else {
            unreachable!()
        };
        ensure!(
            !initialization.post_done,
            "saved light post-update ran twice"
        );
        let highest_source_y = initialization
            .sky_sources
            .as_ref()
            .context("saved sky sources were not prepared")?
            .as_ref()
            .map(|sources| *sources.iter().max().expect("256 sky sources"));
        ensure!(stamp.is_current(), "saved light world changed");
        Ok(DeferredLightInitialization {
            position: initialization.input.position(),
            is_lighted: initialization.input.is_lighted(),
            highest_source_y,
        })
    }

    fn initialized(
        &mut self,
        holders: &mut LoadingHolders,
        request: &DeferredLightId,
        _view: LightQueueView<'_>,
    ) -> Result<()> {
        let stamp = self.worker.stamp.clone();
        let _lease = stamp.lock_current()?;
        let pending = self.pending(holders, request, &stamp)?;
        let PendingState::InitializeLight(initialization) = &pending.state else {
            unreachable!()
        };
        ensure!(
            !initialization.post_done && initialization.sky_sources.is_some(),
            "saved light completion has no prepared sources"
        );
        holders.finish_generation_stage(
            &pending.started,
            GenerationFutureResult::ImposterProtoChunk,
        )?;
        ensure!(stamp.is_current(), "saved light world changed");
        let PendingState::InitializeLight(initialization) = &mut pending.state else {
            unreachable!()
        };
        initialization.post_done = true;
        Ok(())
    }

    fn light_chunk(
        &mut self,
        holders: &mut LoadingHolders,
        request: &DeferredLightId,
    ) -> Result<Option<ChunkPos>> {
        ensure!(
            matches!(self.session, SavedLightSession::Exclusive(_)),
            "saved LIGHT requires a mutable session"
        );
        let stamp = self.worker.stamp.clone();
        let _lease = stamp.lock_current()?;
        let pending = self.pending_chunk(holders, request, &stamp)?;
        let PendingState::Light(light) = &mut pending.state else {
            unreachable!()
        };
        ensure!(!light.pre_done, "saved chunk light pre-update ran twice");
        let position = (!light.initially_lighted).then_some(light.input.position());
        light.pre_done = true;
        if let Some(position) = position {
            self.source_positions.push(position);
        }
        ensure!(stamp.is_current(), "saved light world changed");
        Ok(position)
    }

    fn light_chunk_completed(
        &mut self,
        holders: &mut LoadingHolders,
        request: &DeferredLightId,
        _view: LightQueueView<'_>,
    ) -> Result<()> {
        let stamp = self.worker.stamp.clone();
        let _lease = stamp.lock_current()?;
        let input = {
            let pending = self.pending_chunk(holders, request, &stamp)?;
            let PendingState::Light(light) = &pending.state else {
                unreachable!()
            };
            ensure!(!light.post_done, "saved chunk light post-update ran twice");
            Arc::clone(&light.input)
        };
        let publication = self.session.get().prepare_saved_holder_light_correct(
            &stamp,
            &self.worker.dimension,
            &input,
            true,
        )?;
        let rebases = self.worker.prepare_light_rebases(publication.changes())?;
        self.session
            .get_mut()?
            .apply_saved_holder_light_publication(&stamp, &self.worker.dimension, publication)?;
        self.worker.apply_light_rebases(rebases);
        let pending = self.pending_chunk(holders, request, &stamp)?;
        holders.finish_generation_stage(
            &pending.started,
            GenerationFutureResult::ImposterProtoChunk,
        )?;
        let PendingState::Light(light) = &mut pending.state else {
            unreachable!()
        };
        light.post_done = true;
        ensure!(stamp.is_current(), "saved light world changed");
        Ok(())
    }

    fn source_propagations(
        &mut self,
        holders: &mut LoadingHolders,
        chunks: &[ChunkPos],
        checks: &[[i32; 3]],
    ) -> Result<LightCheckInputs<'_>> {
        ensure!(
            checks.is_empty() && chunks == self.source_positions,
            "saved light has unobserved source or block tasks"
        );
        let stamp = self.worker.stamp.clone();
        let _lease = stamp.lock_current()?;
        let (bounds, has_sky) = self.session.get().saved_holder_light_configuration()?;
        let mut positions = BTreeSet::new();
        let mut required_sky = BTreeSet::new();
        for chunk in chunks {
            for dx in -1i32..=1 {
                for dz in -1i32..=1 {
                    let position = ChunkPos {
                        x: chunk.x.checked_add(dx).context("light source x overflow")?,
                        z: chunk.z.checked_add(dz).context("light source z overflow")?,
                    };
                    positions.insert(position);
                    if dx == 0 || dz == 0 {
                        required_sky.insert(position);
                    }
                }
            }
        }
        let world = self.session.get().capture_saved_holder_light_world(
            &stamp,
            &self.worker.dimension,
            &positions,
        )?;
        let mut sky_sources = BTreeMap::new();
        if has_sky {
            for position in required_sky {
                let retained = self
                    .worker
                    .completed
                    .get(&position)
                    .and_then(|entry| entry.source.light_initialization.as_ref())
                    .map(|light| (&light.started, &light.input, light.sky_sources.as_ref()));
                let pending = self.worker.pending.values().find_map(|entry| {
                    if entry.started.position() != position {
                        return None;
                    }
                    let PendingState::InitializeLight(light) = &entry.state else {
                        return None;
                    };
                    light.post_done.then(|| {
                        (
                            &entry.started,
                            &light.input,
                            light.sky_sources.as_ref().and_then(Option::as_ref),
                        )
                    })
                });
                let (started, input, sources) = retained
                    .or(pending)
                    .context("saved sky source initialization is missing")?;
                ensure!(
                    holders.owns_completed_generation_stage(started),
                    "saved sky source holder changed"
                );
                self.session.get().verify_saved_holder_light_input(
                    &stamp,
                    &self.worker.dimension,
                    input,
                )?;
                sky_sources.insert(
                    position,
                    Arc::clone(sources.context("saved sky sources are missing")?),
                );
            }
        }
        self.propagation = Some(SavedLightPropagation {
            world,
            bounds,
            sky_sources,
        });
        let propagation = self.propagation.as_ref().expect("propagation was prepared");
        Ok(LightCheckInputs {
            world: &propagation.world,
            bounds: propagation.bounds,
            sky_sources: &propagation.sky_sources,
        })
    }

    fn completed(
        &mut self,
        holders: &mut LoadingHolders,
        completion: u64,
        view: LightQueueView<'_>,
    ) -> Result<()> {
        (self.complete)(holders, completion, view)
    }
}

impl Drop for SavedGenerationWorker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.sender.take();
        self.light_sender.take();
    }
}

fn start_light_preparation(
    stamp: &WorldReadStamp,
    stopped: &Arc<AtomicBool>,
    reply_sender: &Sender<WorkerReply>,
) -> Result<(SyncSender<PrepareLightRequest>, Vec<Receiver<()>>)> {
    let (sender, requests) = mpsc::sync_channel::<PrepareLightRequest>(LIGHT_PREPARATION_QUEUE);
    let requests = Arc::new(Mutex::new(requests));
    let mut alive = Vec::with_capacity(LIGHT_PREPARATION_WORKERS);
    for index in 0..LIGHT_PREPARATION_WORKERS {
        let requests = Arc::clone(&requests);
        let replies = reply_sender.clone();
        let stopped = Arc::clone(stopped);
        let stamp = stamp.clone();
        let (lifetime, worker_alive) = mpsc::channel::<()>();
        thread::Builder::new()
            .name(format!("saved-light-preparation-{index}"))
            .spawn(move || {
                let _lifetime = lifetime;
                loop {
                    let request = match requests
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recv()
                    {
                        Ok(request) => request,
                        Err(_) => break,
                    };
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || -> Result<PreparedLight> {
                            ensure!(stamp.is_current(), "saved light world changed");
                            let sections = request.input.initialization_events()?;
                            let sky_sources = request.input.sky_sources()?;
                            ensure!(stamp.is_current(), "saved light world changed");
                            Ok(PreparedLight {
                                sections,
                                sky_sources,
                            })
                        },
                    ));
                    let result = match result {
                        Ok(result) => result.map_err(|error| format!("{error:#}")),
                        Err(_) => Err("saved light preparation panicked".to_owned()),
                    };
                    if stopped.load(Ordering::Acquire)
                        || replies
                            .send(WorkerReply {
                                id: request.id,
                                result: WorkerResult::Light(result),
                            })
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .context("cannot start saved light preparation worker")?;
        alive.push(worker_alive);
    }
    Ok((sender, alive))
}

fn check_worker_alive(receiver: &Receiver<()>, name: &str) -> Result<()> {
    match receiver.try_recv() {
        Err(TryRecvError::Empty) => Ok(()),
        Err(TryRecvError::Disconnected) => anyhow::bail!("{name} stopped unexpectedly"),
        Ok(()) => anyhow::bail!("{name} sent an unexpected lifetime event"),
    }
}

struct WorkerView<'a> {
    worker: &'a mut SavedGenerationWorker,
    session: &'a LoadedSession,
    limit: GenerationStage,
}

struct MutableWorkerView<'a> {
    worker: &'a mut SavedGenerationWorker,
    session: &'a mut LoadedSession,
    visible: &'a VisibleLightSnapshot,
}

impl GenerationTaskWorker for MutableWorkerView<'_> {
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
        WorkerView {
            worker: self.worker,
            session: self.session,
            limit: GenerationStage::Light,
        }
        .persisted_status(holders, position)
    }

    fn start(
        &mut self,
        started: StartedGenerationStage,
        mode: GenerationStepMode,
    ) -> std::result::Result<GenerationDispatch, GenerationDispatchError> {
        if started.stage() != GenerationStage::Light {
            return WorkerView {
                worker: self.worker,
                session: self.session,
                limit: GenerationStage::Light,
            }
            .start(started, mode);
        }
        let result = (|| -> Result<PendingSavedChunkLight> {
            ensure!(
                mode == GenerationStepMode::Loading,
                "saved LIGHT requires loading"
            );
            ensure!(
                self.worker.pending.len() < MAX_PENDING,
                "saved generation queue is full"
            );
            ensure!(
                self.worker.next_id != u64::MAX,
                "saved generation request identity exhausted"
            );
            let position = started.position();
            let binding = self
                .worker
                .light
                .as_ref()
                .context("saved light reader is not bound")?;
            ensure!(
                binding.submitted.contains(&position),
                "saved light was not loaded"
            );
            let source = self
                .worker
                .completed
                .get(&position)
                .context("saved source is missing")?;
            ensure!(
                source.started.same_holder(&started) && source.source.structures.is_some(),
                "saved structures or holder do not match"
            );
            let initialized = source
                .source
                .light_initialization
                .as_ref()
                .filter(|light| light.started.same_holder(&started))
                .map(|light| &light.input)
                .or_else(|| {
                    self.worker.pending.values().find_map(|pending| {
                        if !pending.started.same_holder(&started) {
                            return None;
                        }
                        let PendingState::InitializeLight(light) = &pending.state else {
                            return None;
                        };
                        light.post_done.then_some(&light.input)
                    })
                })
                .context("saved light initialization has not completed")?;
            self.session.verify_saved_holder_light_input(
                &self.worker.stamp,
                &self.worker.dimension,
                initialized,
            )?;
            let input = self.session.capture_saved_holder_light_input(
                &self.worker.stamp,
                &self.worker.dimension,
                position,
                source.source.fingerprint,
            )?;
            let initially_lighted = input.current_lighted();
            let mut visible = VisibleLightSnapshot::new(
                self.visible.has_block_channel(),
                self.visible.has_sky_channel(),
            );
            visible.insert_complete_column(
                position,
                self.visible
                    .complete_column(position)
                    .context("saved LIGHT column is not observed")?,
            );
            let (publication, _) = self.session.prepare_saved_holder_light_publication(
                &self.worker.stamp,
                &self.worker.dimension,
                &visible,
                None,
                Some((position, false)),
            )?;
            let rebases = self.worker.prepare_light_rebases(publication.changes())?;
            let input = match publication.changes().first() {
                Some(change) => input.rebase(change)?,
                None => input,
            };
            self.session.apply_saved_holder_light_publication(
                &self.worker.stamp,
                &self.worker.dimension,
                publication,
            )?;
            self.worker.apply_light_rebases(rebases);
            Ok(PendingSavedChunkLight {
                input: Arc::new(input),
                initially_lighted,
                submitted: false,
                pre_done: false,
                post_done: false,
            })
        })();
        let state = match result {
            Ok(light) => PendingState::Light(light),
            Err(error) => return Err(GenerationDispatchError { started, error }),
        };
        let id = self.worker.next_id;
        self.worker.next_id += 1;
        self.worker
            .pending
            .insert(id, PendingRead { started, state });
        self.worker.pending_order.push_back(id);
        self.worker.ready_light_order.push_back(id);
        Ok(GenerationDispatch::Pending)
    }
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
                GenerationStage::InitializeLight => (|| -> Result<PendingState> {
                    let light = self
                        .worker
                        .light
                        .as_ref()
                        .context("saved light reader is not bound")?;
                    ensure!(
                        light.submitted.contains(&started.position()),
                        "saved light was not submitted for this chunk"
                    );
                    let source = self
                        .worker
                        .completed
                        .get(&started.position())
                        .context("saved EMPTY source is not retained")?;
                    ensure!(
                        source.source.structures.is_some(),
                        "saved structure starts are not restored"
                    );
                    let input = self.session.capture_saved_holder_light_input(
                        &self.worker.stamp,
                        &self.worker.dimension,
                        started.position(),
                        source.source.fingerprint,
                    )?;
                    Ok(PendingState::InitializeLight(PendingSavedLight {
                        input: Arc::new(input),
                        preparing: false,
                        sections: None,
                        submitted: false,
                        pre_done: false,
                        post_done: false,
                        sky_sources: None,
                    }))
                })(),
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
