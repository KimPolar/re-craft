//! Connect loading-ticket changes to holder futures and generation requests.
//!
//! The owner of this coordinator must drive the real player-loading and main
//! executors, validate generation results against the current world, and run
//! queued ticking callbacks in their emitted order. Merely creating a holder
//! or requesting its FULL future never marks a chunk ready.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use native_persistence::save::WorldReadStamp;
use native_world::loaded::ChunkPos;

use crate::{
    accessible_chunk::{GenerationFuture, GenerationFutureResult, accessible_dependencies},
    chunk_visibility::FullChunkStatus,
    distance_updates::{DistanceDriverIdentity, DistanceUpdateDriver, HolderIdentity},
    full_generation::{FullFutureIds, FullGenerationHolder, FullGenerationOwner},
    loading_chunks::{LoadingLevelChange, unloaded_level},
    simulation_player::{PlayerLoadingRelease, PlayerSimulation},
    ticking_preparation::{
        AccessibleRequestId, EntityListenerId, EntityLoadingLinks, EntityRequestId,
        EntityTickingHolder, EntityTickingTransition, FullFuture, FullFutureId, FullFutureResult,
        LoadedStructureStarts, StructureLoadId, TickingExecutorEvent, TickingFutureState,
        TickingHolder, TickingHolderTransition, TickingPreparations, TickingRequestId,
        TickingStatusFuture, entity_ticking_dependencies, ticking_dependencies,
    },
    worldgen::schedule::GenerationStage,
};

#[path = "loading_priority.rs"]
mod priority;
#[path = "loading_status.rs"]
mod status;
use priority::HolderPrioritySink;
pub use priority::{
    HolderLightCapture, HolderLightExecutor, HolderLightHooks, HolderSavedChunkLight,
    HolderTaskDispatchers, PreparedHolderLightWorldPatch,
};
pub use status::HolderStatusDriver;
use status::{HolderStatusTracking, TrackedHolderStatus};

struct HolderLevels {
    ticket: AtomicU8,
    queue: AtomicU8,
}

struct Holder {
    identity: HolderIdentity,
    level: u8,
    // ChunkMap's visible map retains the same holder when its ticket changes.
    levels: Arc<HolderLevels>,
    status: Option<Box<TrackedHolderStatus>>,
    generation: FullGenerationHolder,
    saved_full_source: Option<SavedFullSource>,
    block: TickingHolder,
    entity: EntityTickingHolder,
    generation_task: Option<GenerationTask>,
    staged_generation: bool,
    started_stages: u16,
    generation_claim: Option<Arc<()>>,
    running_stage_claim: Option<Arc<GenerationNeighborhood>>,
}

struct SavedFullSource {
    stamp: WorldReadStamp,
    fingerprint: [u8; 32],
}

fn stage_bit(stage: GenerationStage) -> u16 {
    1 << (stage as u8)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum GenerationTaskState {
    Queued,
    Dispatched,
}

struct GenerationTask {
    id: u64,
    target: GenerationStage,
    state: GenerationTaskState,
    // Readers can observe task cancellation without waiting for the stream.
    read_cancelled: Arc<AtomicBool>,
}

impl GenerationTask {
    fn matches(&self, id: u64, state: GenerationTaskState) -> bool {
        self.id == id && self.state == state
    }
}

impl Drop for GenerationTask {
    fn drop(&mut self) {
        self.read_cancelled.store(true, Ordering::Release);
    }
}

/// One request to produce a FULL chunk for a particular live holder. The
/// caller must retain its world stamp and validate the resulting chunk before
/// delivering completion back to this coordinator.
pub struct FullGenerationRequest {
    position: ChunkPos,
    owner: FullGenerationOwner,
    task: u64,
    read_permit: FullReadPermit,
}

/// A task assigned to the stage-aware generation worker. Cancellation prevents
/// new layers, but a layer already started must still be drained.
pub struct StageGenerationRequest {
    position: ChunkPos,
    owner: FullGenerationOwner,
    task: u64,
    target: GenerationStage,
    cancelled: Arc<AtomicBool>,
    neighborhood: Arc<GenerationNeighborhood>,
}

/// The markers are held for the lifetime of one Java generation task. A
/// started stage can retain the same neighborhood after task cancellation.
struct GenerationNeighborhood {
    min_x: i32,
    min_z: i32,
    width: usize,
    holders: Box<[Arc<()>]>,
}

impl GenerationNeighborhood {
    fn contains(&self, position: ChunkPos, holder: &Holder) -> bool {
        let x = i64::from(position.x) - i64::from(self.min_x);
        let z = i64::from(position.z) - i64::from(self.min_z);
        let Ok(x) = usize::try_from(x) else {
            return false;
        };
        let Ok(z) = usize::try_from(z) else {
            return false;
        };
        if x >= self.width || z >= self.width {
            return false;
        }
        holder
            .generation_claim
            .as_ref()
            .is_some_and(|claim| Arc::ptr_eq(claim, &self.holders[x * self.width + z]))
    }
}

pub enum GenerationRequest {
    Full(FullGenerationRequest),
    Stage(StageGenerationRequest),
}

impl GenerationRequest {
    fn identity(&self) -> (ChunkPos, u64, GenerationStage) {
        match self {
            Self::Full(request) => (request.position, request.task, GenerationStage::Full),
            Self::Stage(request) => (request.position, request.task, request.target),
        }
    }
}

impl StageGenerationRequest {
    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn target(&self) -> GenerationStage {
        self.target
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn mark_for_cancellation(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

const STEP_PENDING: u8 = 0;
const STEP_SUCCESS: u8 = 1;
const STEP_UNAVAILABLE: u8 = 2;
const STEP_EXCEPTIONAL: u8 = 3;

/// Completion of one Java generation operation or shared holder future.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GenerationStepState {
    Pending,
    Success,
    Unavailable,
    Exceptional,
}

impl GenerationStepState {
    fn from_result(result: GenerationFutureResult) -> Self {
        match result {
            GenerationFutureResult::Unavailable => Self::Unavailable,
            GenerationFutureResult::Exceptional => Self::Exceptional,
            _ => Self::Success,
        }
    }

    fn encoded(self) -> u8 {
        match self {
            Self::Pending => STEP_PENDING,
            Self::Success => STEP_SUCCESS,
            Self::Unavailable => STEP_UNAVAILABLE,
            Self::Exceptional => STEP_EXCEPTIONAL,
        }
    }
}

#[derive(Clone, Debug)]
enum GenerationWatchValue {
    Ready(GenerationStepState),
    Pending(Arc<AtomicU8>),
}

/// A started operation and a holder's shared future have different watches.
#[derive(Clone, Debug)]
pub struct GenerationStepWatch(GenerationWatchValue);

impl GenerationStepWatch {
    pub fn state(&self) -> GenerationStepState {
        match &self.0 {
            GenerationWatchValue::Ready(state) => *state,
            GenerationWatchValue::Pending(signal) => match signal.load(Ordering::Acquire) {
                STEP_PENDING => GenerationStepState::Pending,
                STEP_SUCCESS => GenerationStepState::Success,
                STEP_UNAVAILABLE => GenerationStepState::Unavailable,
                STEP_EXCEPTIONAL => GenerationStepState::Exceptional,
                _ => unreachable!("invalid generation completion signal"),
            },
        }
    }
}

struct GenerationFutureWait {
    signal: Arc<AtomicU8>,
    neighborhoods: Vec<Arc<GenerationNeighborhood>>,
}

impl Default for GenerationFutureWait {
    fn default() -> Self {
        Self {
            signal: Arc::new(AtomicU8::new(STEP_PENDING)),
            neighborhoods: Vec::new(),
        }
    }
}

fn complete_generation_wait(
    waits: &mut BTreeMap<u64, GenerationFutureWait>,
    id: u64,
    result: GenerationFutureResult,
) {
    if let Some(wait) = waits.remove(&id) {
        wait.signal.store(
            GenerationStepState::from_result(result).encoded(),
            Ordering::Release,
        );
    }
}

/// A successful stage needs a validated worker result; requesting or starting
/// the stage does not itself make its future available.
pub enum GenerationStep {
    Started(StartedGenerationStage),
    Existing(GenerationFuture),
}

/// Ownership of one started stage on one holder, even if its parent task is
/// later cancelled or replaced. The owner must deliver the validated result.
#[must_use]
pub struct StartedGenerationStage {
    position: ChunkPos,
    owner: FullGenerationOwner,
    stage: GenerationStage,
    signal: Arc<AtomicU8>,
}

impl StartedGenerationStage {
    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn stage(&self) -> GenerationStage {
        self.stage
    }

    pub(crate) fn same_holder(&self, other: &Self) -> bool {
        self.position == other.position && self.owner.same_holder(&other.owner)
    }

    pub(crate) fn watch(&self) -> GenerationStepWatch {
        GenerationStepWatch(GenerationWatchValue::Pending(Arc::clone(&self.signal)))
    }

    pub(crate) fn matches_watch(&self, watch: &GenerationStepWatch) -> bool {
        match &watch.0 {
            GenerationWatchValue::Pending(signal) => Arc::ptr_eq(&self.signal, signal),
            GenerationWatchValue::Ready(_) => false,
        }
    }
}

/// A saved FULL read is needed only while this task remains current. An
/// already-started Java generation stage needs a separate completion path.
#[derive(Clone)]
pub struct FullReadPermit(Arc<AtomicBool>);

impl FullReadPermit {
    pub fn is_active(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }
}

/// Identity of one holder coordinator, including across world reopenings.
#[derive(Clone)]
pub struct LoadingHoldersOwner(Arc<()>);

impl FullGenerationRequest {
    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn read_permit(&self) -> FullReadPermit {
        self.read_permit.clone()
    }
}

/// Live holder instances and their ordered block/entity ticking executor.
/// This coordinator is tied to one distance-manager driver and one world.
pub struct LoadingHolders {
    identity: DistanceDriverIdentity,
    owner: Arc<()>,
    holders: BTreeMap<ChunkPos, Holder>,
    positions: BTreeMap<u64, ChunkPos>,
    visible_holders: BTreeMap<ChunkPos, Arc<HolderLevels>>,
    visible_membership_dirty: bool,
    visible_full: Arc<BTreeSet<ChunkPos>>,
    visible_full_dirty: bool,
    full_ids: FullFutureIds,
    preparations: TickingPreparations,
    links: EntityLoadingLinks,
    status_tracking: Option<HolderStatusTracking>,
    priority_tracking: Option<Arc<()>>,
    requests: VecDeque<GenerationRequest>,
    /// Pending holder futures can be shared by different generation tasks.
    /// Each subscriber retains its task neighborhood until that future ends.
    generation_waits: BTreeMap<u64, GenerationFutureWait>,
    /// Dispatched tasks cancelled by a later ticket demotion. Their owner
    /// must release them before the corresponding holder may be retired.
    retired_generation_tasks: BTreeSet<(ChunkPos, u64)>,
    retired_blocks: BTreeMap<TickingRequestId, ChunkPos>,
    retired_entities: BTreeMap<EntityRequestId, ChunkPos>,
    required_full: Arc<BTreeSet<ChunkPos>>,
    required_full_dirty: bool,
    block_ticking_ready: Arc<BTreeSet<ChunkPos>>,
    entity_ticking_ready: Arc<BTreeSet<ChunkPos>>,
    ticking_ready_dirty: bool,
    next_holder: u64,
    next_block: u64,
    next_entity: u64,
    next_task: u64,
}

impl LoadingHolders {
    pub fn new() -> Result<Self> {
        let preparations = TickingPreparations::with_entity_tracking();
        let links = EntityLoadingLinks::new(&preparations)?;
        Ok(Self {
            identity: DistanceDriverIdentity::default(),
            owner: Arc::new(()),
            holders: BTreeMap::new(),
            positions: BTreeMap::new(),
            visible_holders: BTreeMap::new(),
            visible_membership_dirty: false,
            visible_full: Arc::new(BTreeSet::new()),
            visible_full_dirty: false,
            full_ids: FullFutureIds::default(),
            preparations,
            links,
            status_tracking: None,
            priority_tracking: None,
            requests: VecDeque::new(),
            generation_waits: BTreeMap::new(),
            retired_generation_tasks: BTreeSet::new(),
            retired_blocks: BTreeMap::new(),
            retired_entities: BTreeMap::new(),
            required_full: Arc::new(BTreeSet::new()),
            required_full_dirty: false,
            block_ticking_ready: Arc::new(BTreeSet::new()),
            entity_ticking_ready: Arc::new(BTreeSet::new()),
            ticking_ready_dirty: false,
            next_holder: 0,
            next_block: 0,
            next_entity: 0,
            next_task: 0,
        })
    }

    pub fn owner(&self) -> LoadingHoldersOwner {
        LoadingHoldersOwner(Arc::clone(&self.owner))
    }

    pub fn belongs_to_owner(&self, owner: &LoadingHoldersOwner) -> bool {
        Arc::ptr_eq(&self.owner, &owner.0)
    }

    /// Publish holder membership after one distance-manager update, matching
    /// ChunkMap.promoteChunkMap. Existing holder levels remain live references.
    pub fn promote_visible(&mut self) -> bool {
        if !self.visible_membership_dirty {
            return false;
        }
        self.visible_holders = self
            .holders
            .iter()
            .map(|(&position, holder)| (position, Arc::clone(&holder.levels)))
            .collect();
        self.visible_membership_dirty = false;
        self.visible_full_dirty = true;
        true
    }

    /// Java's ServerChunkCache.hasChunk checks the published holder and its
    /// current ticket level, not the completion of its FULL future.
    pub fn has_visible_full(&self, position: ChunkPos) -> bool {
        self.visible_holders
            .get(&position)
            .is_some_and(|levels| levels.ticket.load(Ordering::Relaxed) <= 33)
    }

    /// Share the published hasChunk membership until it actually changes.
    pub fn visible_full_positions(&mut self) -> &Arc<BTreeSet<ChunkPos>> {
        if self.visible_full_dirty {
            let visible = self
                .visible_holders
                .iter()
                .filter_map(|(&position, levels)| {
                    (levels.ticket.load(Ordering::Relaxed) <= 33).then_some(position)
                })
                .collect();
            if self.visible_full.as_ref() != &visible {
                self.visible_full = Arc::new(visible);
            }
            self.visible_full_dirty = false;
        }
        &self.visible_full
    }

    /// A worker's cached stage belongs only to the holder that produced it.
    pub(crate) fn owns_completed_generation_stage(&self, started: &StartedGenerationStage) -> bool {
        self.holders.get(&started.position).is_some_and(|holder| {
            holder.generation.owns(&started.owner)
                && holder.generation.stage_succeeded(started.stage)
        })
    }

    /// A started operation can outlive its parent task, but must still belong
    /// to the original holder and remain unfinished while its inputs are read.
    pub(crate) fn owns_running_generation_stage(&self, started: &StartedGenerationStage) -> bool {
        started.signal.load(Ordering::Acquire) == STEP_PENDING
            && self.holders.get(&started.position).is_some_and(|holder| {
                holder.generation.owns(&started.owner)
                    && holder.started_stages & stage_bit(started.stage) != 0
            })
    }

    pub(crate) fn generation_stage_succeeded(
        &self,
        position: ChunkPos,
        stage: GenerationStage,
    ) -> bool {
        self.holders
            .get(&position)
            .is_some_and(|holder| holder.generation.stage_succeeded(stage))
    }

    /// Check a dispatched request without completing it. Once demoted, its
    /// task stays cancelled even if the same holder is promoted again.
    pub fn generation_request_needed(&self, request: &FullGenerationRequest) -> Result<bool> {
        let holder = self
            .holders
            .get(&request.position)
            .context("FULL request holder no longer exists")?;
        ensure!(
            holder.generation.owns(&request.owner),
            "FULL generation request belongs to another holder"
        );
        if self
            .retired_generation_tasks
            .contains(&(request.position, request.task))
        {
            return Ok(false);
        }
        ensure!(
            holder.generation_task.as_ref().is_some_and(|task| {
                task.matches(request.task, GenerationTaskState::Dispatched)
            }),
            "FULL generation request is no longer current"
        );
        Ok(!holder.staged_generation
            && holder.generation.allows_full()
            && holder.generation.full_result() != Some(FullFutureResult::Full)
            && holder.started_stages & stage_bit(GenerationStage::Full) == 0)
    }

    /// Chunks whose FULL data is still needed by a live holder or by an older
    /// queued/running callback. This is a retention and prefetch hint, not a
    /// statement that their futures have completed.
    pub fn required_full_positions(&mut self) -> &Arc<BTreeSet<ChunkPos>> {
        if self.required_full_dirty {
            let mut required = self.preparations.required_full_positions();
            required.extend(self.holders.iter().filter_map(|(&position, holder)| {
                (holder.generation.allows_full() && holder.generation.has_full_future())
                    .then_some(position)
            }));
            if self.required_full.as_ref() != &required {
                self.required_full = Arc::new(required);
            }
            self.required_full_dirty = false;
        }
        &self.required_full
    }

    /// Snapshot the current holder futures, not older callbacks retained for
    /// executor ordering. Reuse the shared sets until a future or level changes.
    pub fn ticking_ready_positions(
        &mut self,
    ) -> Result<(Arc<BTreeSet<ChunkPos>>, Arc<BTreeSet<ChunkPos>>)> {
        if self.ticking_ready_dirty {
            let mut blocks = BTreeSet::new();
            let mut entities = BTreeSet::new();
            for (&position, holder) in &self.holders {
                if holder.block.state(&self.preparations)? == TickingFutureState::Available {
                    blocks.insert(position);
                }
                if holder.entity.state(&self.preparations)? == TickingFutureState::Available {
                    entities.insert(position);
                }
            }
            if self.block_ticking_ready.as_ref() != &blocks {
                self.block_ticking_ready = Arc::new(blocks);
            }
            if self.entity_ticking_ready.as_ref() != &entities {
                self.entity_ticking_ready = Arc::new(entities);
            }
            self.ticking_ready_dirty = false;
        }
        Ok((
            Arc::clone(&self.block_ticking_ready),
            Arc::clone(&self.entity_ticking_ready),
        ))
    }

    fn take_generation_work(&mut self, full_only: bool) -> Option<GenerationRequest> {
        loop {
            let queued = self.requests.front()?;
            let (position, task_id, target) = queued.identity();
            let is_full_read = matches!(queued, GenerationRequest::Full(_));
            let Some(holder) = self.holders.get_mut(&position) else {
                self.requests.pop_front();
                continue;
            };
            if !holder.generation_task.as_ref().is_some_and(|task| {
                task.matches(task_id, GenerationTaskState::Queued) && task.target == target
            }) {
                self.requests.pop_front();
                continue;
            }
            if !holder.generation.allows(target) {
                holder.generation_task = None;
                self.requests.pop_front();
                continue;
            }
            if full_only
                && is_full_read
                && target == GenerationStage::Full
                && (holder.generation.full_result() == Some(FullFutureResult::Full)
                    || holder.started_stages & stage_bit(GenerationStage::Full) != 0)
            {
                holder.generation_task = None;
                self.requests.pop_front();
                continue;
            }
            if full_only && is_full_read && holder.staged_generation {
                return None;
            }
            if full_only && !is_full_read {
                return None;
            }
            holder.generation_task.as_mut().expect("queued task").state =
                GenerationTaskState::Dispatched;
            return self.requests.pop_front();
        }
    }

    /// Take the next task in shared scheduling order. A stage-aware owner must
    /// dispatch each variant to the matching worker and later release it.
    pub fn next_generation_work(&mut self) -> Option<GenerationRequest> {
        self.take_generation_work(false)
    }

    pub(crate) fn validate_stage_generation_request(
        &self,
        request: &StageGenerationRequest,
    ) -> Result<()> {
        let holder = self
            .holders
            .get(&request.position)
            .context("generation task holder no longer exists")?;
        ensure!(
            holder.generation.owns(&request.owner),
            "generation task belongs to another holder"
        );
        let current = holder.generation_task.as_ref().is_some_and(|task| {
            task.matches(request.task, GenerationTaskState::Dispatched)
                && task.target == request.target
        });
        let retired = self
            .retired_generation_tasks
            .contains(&(request.position, request.task));
        ensure!(current || retired, "generation task is no longer tracked");
        ensure!(
            !retired || request.is_cancelled(),
            "retired task is not cancelled"
        );
        Ok(())
    }

    /// Take a FULL request for the existing saved reader. Earlier staged work,
    /// including staged FULL, waits for a stage-aware worker.
    pub fn next_generation_request(&mut self) -> Option<FullGenerationRequest> {
        match self.take_generation_work(true)? {
            GenerationRequest::Full(request) => Some(request),
            GenerationRequest::Stage(_) => unreachable!("FULL-only dispatch"),
        }
    }

    /// Return a current request to the worker queue, or release it if its
    /// task was cancelled. Callers control retry and backoff for current work.
    pub fn defer_generation_request(&mut self, request: FullGenerationRequest) -> Result<()> {
        let holder = self
            .holders
            .get_mut(&request.position)
            .context("FULL request holder no longer exists")?;
        ensure!(
            holder.generation.owns(&request.owner),
            "FULL generation request belongs to another holder"
        );
        if self
            .retired_generation_tasks
            .remove(&(request.position, request.task))
        {
            return Ok(());
        }
        let task = holder
            .generation_task
            .as_mut()
            .filter(|task| task.matches(request.task, GenerationTaskState::Dispatched))
            .context("FULL generation request is no longer current")?;
        task.state = GenerationTaskState::Queued;
        self.requests.push_back(GenerationRequest::Full(request));
        Ok(())
    }

    /// Return a stage task for retry, or release it once cancellation is
    /// observed and all of its already-started work has drained.
    pub fn defer_stage_generation(&mut self, request: StageGenerationRequest) -> Result<()> {
        let holder = self
            .holders
            .get_mut(&request.position)
            .context("generation request holder no longer exists")?;
        ensure!(
            holder.generation.owns(&request.owner),
            "generation request belongs to another holder"
        );
        if self
            .retired_generation_tasks
            .remove(&(request.position, request.task))
        {
            return Ok(());
        }
        let task = holder
            .generation_task
            .as_mut()
            .filter(|task| {
                task.matches(request.task, GenerationTaskState::Dispatched)
                    && task.target == request.target
            })
            .context("generation request is no longer current")?;
        task.state = GenerationTaskState::Queued;
        self.requests.push_back(GenerationRequest::Stage(request));
        Ok(())
    }

    /// Release a stage task after its scheduled layer has drained. Successful
    /// stage results are delivered independently with their started tokens.
    pub fn finish_stage_generation(&mut self, request: StageGenerationRequest) -> Result<()> {
        let holder = self
            .holders
            .get_mut(&request.position)
            .context("generation request holder no longer exists")?;
        ensure!(
            holder.generation.owns(&request.owner),
            "generation request belongs to another holder"
        );
        if self
            .retired_generation_tasks
            .remove(&(request.position, request.task))
        {
            return Ok(());
        }
        ensure!(
            holder.generation_task.as_ref().is_some_and(|task| {
                task.matches(request.task, GenerationTaskState::Dispatched)
                    && task.target == request.target
            }),
            "generation request is no longer current"
        );
        holder.generation_task = None;
        Ok(())
    }

    /// Release a cancelled task, including after the holder is promoted again.
    /// A current request still needed by a holder must be deferred for retry.
    pub fn discard_unneeded_generation_request(
        &mut self,
        request: FullGenerationRequest,
    ) -> Result<()> {
        let holder = self
            .holders
            .get_mut(&request.position)
            .context("FULL request holder no longer exists")?;
        ensure!(
            holder.generation.owns(&request.owner),
            "FULL generation request belongs to another holder"
        );
        if self
            .retired_generation_tasks
            .remove(&(request.position, request.task))
        {
            return Ok(());
        }
        ensure!(
            holder.generation_task.as_ref().is_some_and(|task| {
                task.matches(request.task, GenerationTaskState::Dispatched)
            }) && (holder.staged_generation
                || !holder.generation.allows_full()
                || holder.generation.full_result() == Some(FullFutureResult::Full)
                || holder.started_stages & stage_bit(GenerationStage::Full) != 0),
            "FULL generation request is current"
        );
        holder.generation_task = None;
        Ok(())
    }

    /// Deliver a validated FULL result for the current task and holder. A
    /// cancelled saved read alone does not prove that Java had started its
    /// FULL stage; release it and return false instead of publishing it. An
    /// actual late stage result needs a separate verified path.
    pub fn complete_full_generation(&mut self, request: FullGenerationRequest) -> Result<bool> {
        self.complete_full_generation_with_source(request, None)
    }

    /// Complete a saved FULL read whose matching chunk has already attached to
    /// the live session. The caller must hold `stamp`'s current read lease from
    /// source validation until this method returns.
    pub fn complete_saved_full_generation(
        &mut self,
        request: FullGenerationRequest,
        stamp: &WorldReadStamp,
        fingerprint: [u8; 32],
    ) -> Result<bool> {
        ensure!(stamp.is_current(), "saved FULL source became stale");
        self.complete_full_generation_with_source(
            request,
            Some(SavedFullSource {
                stamp: stamp.clone(),
                fingerprint,
            }),
        )
    }

    fn complete_full_generation_with_source(
        &mut self,
        request: FullGenerationRequest,
        saved_source: Option<SavedFullSource>,
    ) -> Result<bool> {
        self.ticking_ready_dirty = true;
        let holder = self
            .holders
            .get_mut(&request.position)
            .context("FULL request holder no longer exists")?;
        ensure!(
            holder.generation.owns(&request.owner),
            "FULL generation request belongs to another holder"
        );
        if self
            .retired_generation_tasks
            .remove(&(request.position, request.task))
        {
            return Ok(false);
        }
        ensure!(
            holder.generation_task.as_ref().is_some_and(|task| {
                task.matches(request.task, GenerationTaskState::Dispatched)
            }),
            "FULL generation request is no longer current"
        );
        if holder.staged_generation
            || holder.generation.full_result() == Some(FullFutureResult::Full)
            || holder.started_stages & stage_bit(GenerationStage::Full) != 0
        {
            holder.generation_task = None;
            return Ok(false);
        }
        let completion = holder
            .generation
            .complete_full(&request.owner, &mut self.full_ids)?;
        holder.generation_task = None;
        // A failed notification must not expose an otherwise unverified source.
        holder.saved_full_source = None;
        if let Some((id, result)) = completion {
            self.preparations.complete_if_registered(id, result)?;
            let result = match result {
                FullFutureResult::Full => GenerationFutureResult::LevelChunk,
                FullFutureResult::Unavailable => GenerationFutureResult::Unavailable,
                FullFutureResult::Exceptional => GenerationFutureResult::Exceptional,
            };
            complete_generation_wait(&mut self.generation_waits, id.0, result);
        }
        holder.saved_full_source = saved_source;
        Ok(true)
    }

    pub fn block_state(&self, position: ChunkPos) -> Result<TickingFutureState> {
        match self.holders.get(&position) {
            Some(holder) => holder.block.state(&self.preparations),
            None => Ok(TickingFutureState::Unavailable),
        }
    }

    /// Return the last applied FULL result for this holder, if one exists.
    /// A waiting future or disallowed FULL status does not count as success.
    pub fn full_result(&self, position: ChunkPos) -> Option<FullFutureResult> {
        self.holders.get(&position)?.generation.full_result()
    }

    /// The source independently verified when this holder completed FULL.
    /// Callers must retain a current read lease while using the result.
    pub fn saved_full_source(
        &self,
        position: ChunkPos,
        stamp: &WorldReadStamp,
    ) -> Option<[u8; 32]> {
        let holder = self.holders.get(&position)?;
        if holder.generation.full_result() != Some(FullFutureResult::Full) {
            return None;
        }
        let source = holder.saved_full_source.as_ref()?;
        (stamp.is_current() && source.stamp.same_revision(stamp)).then_some(source.fingerprint)
    }

    pub fn entity_state(&self, position: ChunkPos) -> Result<TickingFutureState> {
        match self.holders.get(&position) {
            Some(holder) => holder.entity.state(&self.preparations),
            None => Ok(TickingFutureState::Unavailable),
        }
    }

    /// The holder's currently exposed future, not an older callback that may
    /// still be draining after a ticket change. Use this with a confirmation
    /// registry bound to this coordinator's preparations.
    pub fn ticking_status_future(
        &mut self,
        position: ChunkPos,
        status: FullChunkStatus,
    ) -> Result<Option<TickingStatusFuture>> {
        let Some(holder) = self.holders.get(&position) else {
            return Ok(None);
        };
        match status {
            FullChunkStatus::BlockTicking => holder
                .block
                .current_request()
                .map(|id| self.preparations.block_status_future(id))
                .transpose(),
            FullChunkStatus::EntityTicking => holder
                .entity
                .current_request()
                .map(|id| self.preparations.entity_status_future(id))
                .transpose(),
            FullChunkStatus::Inaccessible | FullChunkStatus::Full => Ok(None),
        }
    }

    /// Inspect the next event before taking it, so a blocked worker start does
    /// not discard the event or allow a later callback to overtake it.
    pub fn peek_executor_event(&self) -> Option<TickingExecutorEvent> {
        self.preparations.peek_executor_event()
    }

    /// The event loop must dispatch each block event at this executor position
    /// before taking later events; entity events go to `deliver_entity_event`.
    pub fn next_executor_event(&mut self) -> Option<TickingExecutorEvent> {
        self.preparations.next_executor_event()
    }

    pub fn preparations_mut(&mut self) -> &mut TickingPreparations {
        self.required_full_dirty = true;
        self.ticking_ready_dirty = true;
        &mut self.preparations
    }

    pub(crate) fn can_queue_structure_load(&self) -> bool {
        self.preparations.can_queue_structure_load()
    }

    pub(crate) fn queue_structure_load(
        &mut self,
        owner: &Arc<()>,
        starts: Arc<LoadedStructureStarts>,
    ) -> Result<StructureLoadId> {
        self.preparations.queue_structure_load(owner, starts)
    }

    pub(crate) fn dispatch_structure_load(
        &mut self,
        owner: &Arc<()>,
        id: StructureLoadId,
    ) -> Result<()> {
        self.preparations.dispatch_structure_load(owner, id)
    }

    pub fn deliver_entity_event(
        &mut self,
        player: &mut PlayerSimulation,
        listener: EntityListenerId,
        state: TickingFutureState,
    ) -> Result<()> {
        self.links
            .deliver(&self.preparations, player, listener, state)
    }

    /// Retire demoted requests only after their callbacks and listeners have
    /// drained. Completed FULL identities can then leave the executor cache.
    pub fn reap_retired(&mut self) {
        let before = self.retired_blocks.len() + self.retired_entities.len();
        self.retired_blocks
            .retain(|id, _| !matches!(self.preparations.retire(*id), Ok(true) | Ok(false)));
        self.retired_entities
            .retain(|id, _| !matches!(self.preparations.retire_entity(*id), Ok(true) | Ok(false)));
        let status_reaped = self.reap_retired_accessible();
        if status_reaped || before != self.retired_blocks.len() + self.retired_entities.len() {
            self.preparations.prune_unused_generation_futures();
            self.required_full_dirty = true;
        }
    }

    /// Forget a holder only after the world owner has finished its actual
    /// unload/save and all older callbacks and generation tasks have drained.
    pub fn retire_unloaded_holder(&mut self, position: ChunkPos) -> Result<bool> {
        self.check_status_tracking()?;
        self.reap_retired();
        let Some(holder) = self.holders.get(&position) else {
            return Ok(false);
        };
        ensure!(
            holder.level >= unloaded_level()
                && holder.generation_task.is_none()
                && holder.started_stages == 0
                && holder
                    .generation_claim
                    .as_ref()
                    .is_none_or(|claim| Arc::strong_count(claim) == 1)
                && self
                    .retired_generation_tasks
                    .range((position, u64::MIN)..=(position, u64::MAX))
                    .next()
                    .is_none()
                && holder.block.current_request().is_none()
                && holder.entity.current_request().is_none()
                && holder
                    .status
                    .as_ref()
                    .is_none_or(|status| status.is_inaccessible())
                && !self.retired_blocks.values().any(|&pos| pos == position)
                && !self.retired_entities.values().any(|&pos| pos == position)
                && !self.has_retired_accessible_at(position)
                && !self.links.has_pending_at(position),
            "loading holder still has active work"
        );
        let identity = holder.identity;
        self.holders.remove(&position);
        self.positions.remove(&identity.id);
        self.visible_membership_dirty = true;
        self.visible_full_dirty = true;
        self.required_full_dirty = true;
        self.ticking_ready_dirty = true;
        self.reap_retired();
        Ok(true)
    }

    /// A saved-light unload can follow only after the holder and its callbacks
    /// have been retired through `retire_unloaded_holder`.
    pub(crate) fn saved_light_holder_retired(&self, position: ChunkPos) -> Result<bool> {
        self.check_status_tracking()?;
        Ok(!self.holders.contains_key(&position))
    }

    fn position(&self, identity: HolderIdentity) -> Result<ChunkPos> {
        let position = *self
            .positions
            .get(&identity.id)
            .context("loading holder identity is unknown")?;
        ensure!(
            self.holders.get(&position).map(|holder| holder.identity) == Some(identity),
            "loading holder identity changed"
        );
        Ok(position)
    }

    fn validate_generation_neighborhood(
        &self,
        center: ChunkPos,
        target: GenerationStage,
    ) -> Result<()> {
        for position in target.generation_layer_positions(GenerationStage::Empty, center)? {
            ensure!(
                self.holders.contains_key(&position),
                "generation task holder is missing at {position:?}"
            );
        }
        Ok(())
    }

    fn claim_generation_neighborhood(
        &mut self,
        center: ChunkPos,
        target: GenerationStage,
    ) -> Result<Arc<GenerationNeighborhood>> {
        self.validate_generation_neighborhood(center, target)?;
        let radius = if target == GenerationStage::Empty {
            0
        } else {
            target.accumulated().len() - 1
        };
        let width = radius * 2 + 1;
        let positions = target.generation_layer_positions(GenerationStage::Empty, center)?;
        let mut holders = Vec::with_capacity(width * width);
        let mut first = None;
        for position in positions {
            first.get_or_insert(position);
            let holder = self
                .holders
                .get_mut(&position)
                .expect("neighborhood validated");
            holders.push(Arc::clone(
                holder.generation_claim.get_or_insert_with(|| Arc::new(())),
            ));
        }
        let first = first.expect("a generation neighborhood contains its center");
        debug_assert_eq!(holders.len(), width * width);
        Ok(Arc::new(GenerationNeighborhood {
            min_x: first.x,
            min_z: first.z,
            width,
            holders: holders.into_boxed_slice(),
        }))
    }

    /// Replace the holder's task after a higher request or ticket demotion.
    /// Java schedules the replacement before cancelling the previous task.
    fn reschedule_generation(
        &mut self,
        position: ChunkPos,
        target: Option<GenerationStage>,
    ) -> Result<()> {
        self.reschedule_generation_with_claim(position, target, None)
    }

    fn reschedule_generation_with_claim(
        &mut self,
        position: ChunkPos,
        target: Option<GenerationStage>,
        prepared: Option<Arc<GenerationNeighborhood>>,
    ) -> Result<()> {
        let staged = self
            .holders
            .get(&position)
            .context("generation holder is missing")?
            .staged_generation;
        let neighborhood = match target {
            Some(target) if target != GenerationStage::Full || staged => Some(match prepared {
                Some(claim) => claim,
                None => self.claim_generation_neighborhood(position, target)?,
            }),
            _ => {
                ensure!(prepared.is_none(), "unexpected generation neighborhood");
                None
            }
        };
        let holder = self.holders.get_mut(&position).expect("holder was checked");
        let next = if let Some(target) = target {
            let id = self.next_task;
            self.next_task = self
                .next_task
                .checked_add(1)
                .context("generation task identity exhausted")?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let owner = holder.generation.owner();
            let request = if target == GenerationStage::Full && !holder.staged_generation {
                GenerationRequest::Full(FullGenerationRequest {
                    position,
                    owner,
                    task: id,
                    read_permit: FullReadPermit(Arc::clone(&cancelled)),
                })
            } else {
                GenerationRequest::Stage(StageGenerationRequest {
                    position,
                    owner,
                    task: id,
                    target,
                    cancelled: Arc::clone(&cancelled),
                    neighborhood: neighborhood.expect("stage neighborhood was claimed"),
                })
            };
            self.requests.push_back(request);
            Some(GenerationTask {
                id,
                target,
                state: GenerationTaskState::Queued,
                read_cancelled: cancelled,
            })
        } else {
            None
        };
        let previous = std::mem::replace(&mut holder.generation_task, next);
        if let Some(previous) = previous {
            if previous.state == GenerationTaskState::Dispatched {
                ensure!(
                    self.retired_generation_tasks
                        .insert((position, previous.id)),
                    "cancelled generation task is already retired"
                );
            }
        }
        Ok(())
    }

    /// A raw saved FULL read cannot supply the ordering or intermediate
    /// results required by stage-aware work. Replace an outstanding legacy
    /// read before handing this holder to the staged worker.
    fn enable_staged_generation(&mut self, position: ChunkPos) -> Result<()> {
        let holder = self
            .holders
            .get(&position)
            .context("generation holder is missing")?;
        if holder.staged_generation {
            return Ok(());
        }
        ensure!(
            holder.generation.full_result_unchecked() != Some(FullFutureResult::Full)
                || holder.generation.stage_was_started(GenerationStage::Full),
            "legacy FULL read has no verified generation-stage history"
        );
        let replace_full = holder
            .generation_task
            .as_ref()
            .is_some_and(|task| task.target == GenerationStage::Full);
        let prepared = if replace_full {
            Some(self.claim_generation_neighborhood(position, GenerationStage::Full)?)
        } else {
            None
        };
        self.holders
            .get_mut(&position)
            .expect("holder was checked")
            .staged_generation = true;
        if replace_full {
            self.reschedule_generation_with_claim(position, Some(GenerationStage::Full), prepared)?;
        }
        Ok(())
    }

    /// Request a stage from the actual holder. Non-FULL requests activate the
    /// stage-aware path. Missing holders stop the Java range request;
    /// disallowed stages return the shared unavailable future.
    pub fn request_generation_stage(
        &mut self,
        position: ChunkPos,
        stage: GenerationStage,
    ) -> Result<Option<GenerationFuture>> {
        self.check_status_tracking()?;
        let Some(holder) = self.holders.get(&position) else {
            return Ok(None);
        };
        if (stage != GenerationStage::Full || self.status_tracking.is_some())
            && holder.generation.allows(stage)
        {
            self.enable_staged_generation(position)?;
        }
        let Some(holder) = self.holders.get_mut(&position) else {
            return Ok(None);
        };
        let future = holder.generation.request_stage(stage, &mut self.full_ids)?;
        let needs_task = future.result.is_none()
            && holder
                .generation_task
                .as_ref()
                .is_none_or(|task| stage > task.target);
        if needs_task {
            self.reschedule_generation(position, Some(stage))?;
        }
        self.required_full_dirty = true;
        Ok(Some(future))
    }

    /// Prepare the accessible future from these holders' actual stage slots.
    /// Stage work and holder visibility still need their real session owners.
    pub fn start_accessible(&mut self, id: AccessibleRequestId, center: ChunkPos) -> Result<()> {
        self.check_status_tracking()?;
        ensure!(
            self.preparations.accessible_state(id).is_none(),
            "accessible request identity is already registered"
        );
        let dependencies = accessible_dependencies(center);
        for &(position, stage) in &dependencies {
            let Some(holder) = self.holders.get(&position) else {
                break;
            };
            if !holder.generation.allows(stage) {
                continue;
            }
            if !holder.staged_generation {
                ensure!(
                    holder.generation.full_result_unchecked() != Some(FullFutureResult::Full)
                        || holder.generation.stage_was_started(GenerationStage::Full),
                    "legacy FULL read has no verified generation-stage history"
                );
            }
            let task = holder.generation_task.as_ref();
            let switches_full = !holder.staged_generation
                && task.is_some_and(|task| task.target == GenerationStage::Full);
            let needs_task = holder.generation.stage_pending_or_missing(stage)
                && task.is_none_or(|task| stage > task.target);
            let target = if switches_full {
                Some(GenerationStage::Full)
            } else if needs_task {
                Some(stage)
            } else {
                None
            };
            if let Some(target) = target {
                self.validate_generation_neighborhood(position, target)?;
            }
        }
        let mut sources = [None; 9];
        for (index, (position, stage)) in dependencies.into_iter().enumerate() {
            if self
                .holders
                .get(&position)
                .is_some_and(|holder| holder.generation.allows(stage))
            {
                self.enable_staged_generation(position)?;
            }
            let Some(future) = self.request_generation_stage(position, stage)? else {
                break;
            };
            sources[index] = Some(future);
        }
        let mut index = 0;
        self.preparations
            .start_accessible(id, center, |position, stage| {
                debug_assert_eq!(dependencies[index], (position, stage));
                let result = sources[index];
                index += 1;
                result
            })?;
        self.required_full_dirty = true;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn begin_stage_for_test(
        &mut self,
        position: ChunkPos,
        stage: GenerationStage,
    ) -> Result<StartedGenerationStage> {
        match self.begin_generation_stage(position, stage)? {
            Some(GenerationStep::Started(started)) => Ok(started),
            _ => anyhow::bail!("test stage was not started"),
        }
    }

    /// Acquire a stage on this exact holder. Only a real worker may finish a
    /// started token, after validating its world and generation inputs.
    fn begin_generation_stage(
        &mut self,
        position: ChunkPos,
        stage: GenerationStage,
    ) -> Result<Option<GenerationStep>> {
        let Some(holder) = self.holders.get(&position) else {
            return Ok(None);
        };
        if !holder.generation.allows(stage) {
            let holder = self.holders.get_mut(&position).expect("holder was checked");
            return Ok(Some(GenerationStep::Existing(
                holder.generation.request_stage(stage, &mut self.full_ids)?,
            )));
        }
        ensure!(
            holder.generation.full_result_unchecked() != Some(FullFutureResult::Full)
                || holder.generation.stage_was_started(stage),
            "legacy FULL read has no verified generation-stage history"
        );
        if !holder.generation.stage_was_started(stage) {
            if let Some(parent) = stage.previous() {
                ensure!(
                    holder.generation.stage_succeeded(parent),
                    "generation stage parent is not complete"
                );
            }
        }
        self.enable_staged_generation(position)?;
        let holder = self.holders.get_mut(&position).expect("holder was checked");
        if !holder.generation.acquire_stage(stage)? {
            return Ok(Some(GenerationStep::Existing(
                holder.generation.request_stage(stage, &mut self.full_ids)?,
            )));
        }
        let bit = stage_bit(stage);
        ensure!(
            holder.started_stages & bit == 0,
            "stage already has an owner"
        );
        holder.started_stages |= bit;
        Ok(Some(GenerationStep::Started(StartedGenerationStage {
            position,
            owner: holder.generation.owner(),
            stage,
            signal: Arc::new(AtomicU8::new(STEP_PENDING)),
        })))
    }

    /// Start or share one stage within the exact neighborhood retained by a
    /// dispatched task. The worker must still check its world inputs and the
    /// layer's dependencies before doing any generation or loading.
    pub fn begin_claimed_generation_stage(
        &mut self,
        request: &StageGenerationRequest,
        position: ChunkPos,
        stage: GenerationStage,
    ) -> Result<Option<GenerationStep>> {
        let center = self
            .holders
            .get(&request.position)
            .context("generation task holder no longer exists")?;
        ensure!(
            center.generation.owns(&request.owner),
            "generation task belongs to another holder"
        );
        ensure!(
            !request.is_cancelled()
                && center.generation_task.as_ref().is_some_and(|task| {
                    task.matches(request.task, GenerationTaskState::Dispatched)
                        && task.target == request.target
                }),
            "generation task is cancelled or no longer current"
        );
        ensure!(
            stage <= request.target,
            "stage exceeds the generation task target"
        );
        let holder = self
            .holders
            .get(&position)
            .context("generation holder is missing")?;
        ensure!(
            request.neighborhood.contains(position, holder),
            "generation holder is outside the task neighborhood"
        );
        if holder.generation.allows(stage) && !holder.generation.stage_was_started(stage) {
            ensure!(
                holder.running_stage_claim.is_none(),
                "holder already has a running stage"
            );
        }
        let step = self.begin_generation_stage(position, stage)?;
        match &step {
            Some(GenerationStep::Started(_)) => {
                let holder = self.holders.get_mut(&position).expect("holder was checked");
                holder.running_stage_claim = Some(Arc::clone(&request.neighborhood));
            }
            Some(GenerationStep::Existing(future)) if future.result.is_none() => {
                self.generation_waits
                    .entry(future.id.0)
                    .or_default()
                    .neighborhoods
                    .push(Arc::clone(&request.neighborhood));
            }
            _ => {}
        }
        Ok(step)
    }

    pub(crate) fn watch_claimed_generation_future(
        &self,
        request: &StageGenerationRequest,
        future: GenerationFuture,
    ) -> Result<GenerationStepWatch> {
        if let Some(result) = future.result {
            return Ok(GenerationStepWatch(GenerationWatchValue::Ready(
                GenerationStepState::from_result(result),
            )));
        }
        let wait = self
            .generation_waits
            .get(&future.id.0)
            .context("generation future is not being watched")?;
        ensure!(
            wait.neighborhoods
                .iter()
                .any(|claim| Arc::ptr_eq(claim, &request.neighborhood)),
            "generation future belongs to another task"
        );
        Ok(GenerationStepWatch(GenerationWatchValue::Pending(
            Arc::clone(&wait.signal),
        )))
    }

    /// Deliver a real stage result even after its task was cancelled. The
    /// token prevents a later holder at the same position accepting it.
    pub fn finish_generation_stage(
        &mut self,
        started: &StartedGenerationStage,
        result: GenerationFutureResult,
    ) -> Result<()> {
        ensure!(
            started.signal.load(Ordering::Acquire) == STEP_PENDING,
            "generation operation is already finished"
        );
        let holder = self
            .holders
            .get_mut(&started.position)
            .context("generation holder no longer exists")?;
        ensure!(
            holder.generation.owns(&started.owner),
            "generation stage belongs to another holder"
        );
        let bit = stage_bit(started.stage);
        ensure!(
            holder.started_stages & bit != 0,
            "generation stage is not running"
        );
        let completion = holder.generation.complete_stage(
            &started.owner,
            &mut self.full_ids,
            started.stage,
            result,
        )?;
        if started.stage == GenerationStage::Full {
            // A stage-produced result has no independently verified disk source.
            holder.saved_full_source = None;
        }
        holder.started_stages &= !bit;
        let running_claim = holder.running_stage_claim.take();
        if let Some(completion) = completion {
            self.preparations
                .complete_generation_if_registered(completion.id, completion.result)?;
            complete_generation_wait(
                &mut self.generation_waits,
                completion.id.0,
                completion.result,
            );
        }
        drop(running_claim);
        started.signal.store(STEP_SUCCESS, Ordering::Release);
        self.required_full_dirty = true;
        self.ticking_ready_dirty = true;
        Ok(())
    }

    /// A failed Java operation completes its own future exceptionally without
    /// publishing a successful holder future. The holder remains retained until
    /// the owning session is stopped or explicitly recovers the failure.
    pub fn fail_generation_stage(&mut self, started: &StartedGenerationStage) -> Result<()> {
        let holder = self
            .holders
            .get(&started.position)
            .context("generation holder no longer exists")?;
        ensure!(
            holder.generation.owns(&started.owner)
                && holder.started_stages & stage_bit(started.stage) != 0,
            "generation stage is not running on this holder"
        );
        ensure!(
            started
                .signal
                .compare_exchange(
                    STEP_PENDING,
                    STEP_EXCEPTIONAL,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok(),
            "generation operation is already finished"
        );
        Ok(())
    }

    /// Replace prior ProtoChunk futures only after the worker actually turns
    /// this holder's ProtoChunk into a LevelChunk. Loading an already wrapped
    /// LevelChunk must not call this. Java performs the replacement during the
    /// FULL stage, before that stage's future completes.
    pub fn replace_generation_proto_chunks(
        &mut self,
        started: &StartedGenerationStage,
    ) -> Result<()> {
        ensure!(
            started.stage == GenerationStage::Full,
            "only a running FULL stage can convert a ProtoChunk"
        );
        let holder = self
            .holders
            .get_mut(&started.position)
            .context("generation holder no longer exists")?;
        ensure!(
            holder.generation.owns(&started.owner),
            "generation stage belongs to another holder"
        );
        ensure!(
            holder.started_stages & stage_bit(GenerationStage::Full) != 0,
            "FULL generation stage is not running"
        );
        holder
            .generation
            .replace_proto_chunks(&started.owner, &mut self.full_ids)
    }

    fn full_futures(
        &mut self,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<BTreeMap<ChunkPos, FullFuture>> {
        let mut futures = BTreeMap::new();
        for position in positions {
            let Some(future) = self.request_generation_stage(position, GenerationStage::Full)?
            else {
                // Java stops requesting the range at the first missing holder.
                break;
            };
            let result = match future.result {
                None => None,
                Some(GenerationFutureResult::LevelChunk) => Some(FullFutureResult::Full),
                Some(GenerationFutureResult::Unavailable) => Some(FullFutureResult::Unavailable),
                Some(GenerationFutureResult::Exceptional) => Some(FullFutureResult::Exceptional),
                Some(_) => anyhow::bail!("FULL future contains a non-LevelChunk"),
            };
            futures.insert(
                position,
                FullFuture {
                    id: FullFutureId(future.id.0),
                    result,
                },
            );
        }
        Ok(futures)
    }
}

impl DistanceUpdateDriver for LoadingHolders {
    fn identity(&self) -> &DistanceDriverIdentity {
        &self.identity
    }

    fn schedule(&mut self, change: LoadingLevelChange) -> Result<Option<HolderIdentity>> {
        self.check_status_tracking()?;
        self.ticking_ready_dirty = true;
        if let Some(holder) = self.holders.get_mut(&change.position) {
            if holder.level == change.level {
                return Ok(None);
            }
            self.visible_full_dirty |= (holder.level <= 33) != (change.level <= 33);
            holder.level = change.level;
            holder.levels.ticket.store(change.level, Ordering::Relaxed);
            holder.block.set_ticket_level(i32::from(change.level));
            holder.entity.set_ticket_level(i32::from(change.level));
            return Ok(Some(holder.identity));
        }
        if change.level >= unloaded_level() {
            return Ok(None);
        }
        let id = self.next_holder;
        self.next_holder = self
            .next_holder
            .checked_add(1)
            .context("loading holder identity exhausted")?;
        // Java's identity hash is process-specific. This stable native hash
        // preserves one ordering within this coordinator, not cross-JVM IDs.
        let identity = HolderIdentity {
            id,
            identity_hash: (id ^ (id >> 32)) as u32,
        };
        let level = i32::from(change.level);
        let status = self.status_tracking.as_ref().map(|_| Box::default());
        self.holders.insert(
            change.position,
            Holder {
                identity,
                level: change.level,
                levels: Arc::new(HolderLevels {
                    ticket: AtomicU8::new(change.level),
                    queue: AtomicU8::new(unloaded_level()),
                }),
                status,
                generation: FullGenerationHolder::default(),
                saved_full_source: None,
                block: TickingHolder::new(change.position, level, &self.preparations),
                entity: EntityTickingHolder::new(change.position, level, &self.preparations),
                generation_task: None,
                staged_generation: false,
                started_stages: 0,
                generation_claim: None,
                running_stage_claim: None,
            },
        );
        self.positions.insert(id, change.position);
        self.visible_membership_dirty = true;
        Ok(Some(identity))
    }

    fn update_highest_allowed_status(&mut self, identity: HolderIdentity) -> Result<()> {
        self.check_status_tracking()?;
        let position = self.position(identity)?;
        self.required_full_dirty = true;
        self.ticking_ready_dirty = true;
        let holder = self.holders.get_mut(&position).expect("scheduled holder");
        let previous = holder.generation.highest_allowed();
        let mut notification_error = None;
        let generation_waits = &mut self.generation_waits;
        holder
            .generation
            .update_highest_allowed_status(i32::from(holder.level), |completion| {
                if let Err(error) = self
                    .preparations
                    .complete_generation_if_registered(completion.id, completion.result)
                {
                    notification_error = Some(error);
                } else {
                    complete_generation_wait(generation_waits, completion.id.0, completion.result);
                }
            });
        let replacement = (holder.generation.highest_allowed() < previous
            && holder.generation_task.is_some())
        .then(|| holder.generation.highest_unstarted_request());
        if let Some(target) = replacement {
            self.reschedule_generation(position, target)?;
        }
        if let Some(error) = notification_error {
            return Err(error);
        }
        Ok(())
    }

    fn update_futures(&mut self, identity: HolderIdentity) -> Result<()> {
        let position = self.position(identity)?;
        ensure!(
            self.status_tracking.is_none(),
            "status-tracked holders require a synchronous status driver"
        );
        self.required_full_dirty = true;
        self.ticking_ready_dirty = true;
        self.update_block_future(position)?;
        self.update_entity_future(position)?;
        Ok(())
    }

    fn register_player_loading_release(&mut self, token: PlayerLoadingRelease) -> Result<()> {
        self.check_status_tracking()?;
        let holder = self
            .holders
            .get(&token.position())
            .context("player-loading holder is missing")?;
        self.links
            .register(&mut self.preparations, &holder.entity, token)
    }
}

#[cfg(test)]
#[path = "loading_holders_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "loading_stage_tests.rs"]
mod stage_tests;

#[cfg(test)]
#[path = "visible_holders_tests.rs"]
mod visible_tests;

#[cfg(test)]
#[path = "loading_status_tests.rs"]
mod status_tests;

#[cfg(test)]
#[path = "loading_priority_tests.rs"]
mod priority_tests;

#[cfg(test)]
#[path = "loading_light_tests.rs"]
mod light_tests;
