//! Tick containers created when a generated ProtoChunk becomes a LevelChunk.
//!
//! Saved proto ticks remain pending during postprocessing. New ticks can be
//! scheduled meanwhile, but must not duplicate the pending identities.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use native_resources::packs::ResourceId;
use native_world::loaded::ChunkPos;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedTick {
    pub kind: String,
    pub position: [i32; 3],
    pub delay: i32,
    pub priority: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduledTick {
    pub kind: String,
    pub position: [i32; 3],
    pub trigger: i64,
    pub priority: i32,
    pub sub_tick: i64,
}

fn compare(a: &ScheduledTick, b: &ScheduledTick) -> Ordering {
    (a.trigger, a.priority, a.sub_tick).cmp(&(b.trigger, b.priority, b.sub_tick))
}

fn tick_order(tick: &ScheduledTick) -> (i64, i32, i64) {
    (tick.trigger, tick.priority, tick.sub_tick)
}

fn canonical(kind: &str) -> Result<String> {
    let id = ResourceId::parse(kind)?;
    Ok(format!("{}:{}", id.namespace, id.path))
}

/// Models Java's pending list, uniqueness set and PriorityQueue. Construct
/// one separately for blocks and fluids; type IDs must be from the active
/// registry. This alone does not make a generated chunk playable or saveable.
#[derive(Clone, Eq, PartialEq)]
pub struct ChunkTicks {
    chunk: ChunkPos,
    pending: Option<Vec<SavedTick>>,
    identities: BTreeSet<([i32; 3], String)>,
    heap: Vec<ScheduledTick>,
}

impl ChunkTicks {
    /// Whether the container has no saved, queued, or reserved tick identities.
    pub(crate) fn is_empty(&self) -> bool {
        self.pending.as_ref().is_none_or(Vec::is_empty)
            && self.heap.is_empty()
            && self.identities.is_empty()
    }

    pub fn from_saved(chunk: ChunkPos, mut ticks: Vec<SavedTick>) -> Result<Self> {
        ensure!(ticks.len() <= i32::MAX as usize, "too many pending ticks");
        let mut identities = BTreeSet::new();
        for tick in &mut ticks {
            tick.kind = canonical(&tick.kind)?;
            Self::validate(chunk, tick.position, tick.priority)?;
            // Java retains duplicate saved ticks but deduplicates new schedules.
            identities.insert((tick.position, tick.kind.clone()));
        }
        Ok(Self {
            chunk,
            pending: Some(ticks),
            identities,
            heap: Vec::new(),
        })
    }

    fn validate(chunk: ChunkPos, pos: [i32; 3], priority: i32) -> Result<()> {
        ensure!(
            pos[0].div_euclid(16) == chunk.x && pos[2].div_euclid(16) == chunk.z,
            "tick is outside its chunk"
        );
        ensure!((-3..=3).contains(&priority), "invalid tick priority");
        Ok(())
    }

    pub fn contains(&self, kind: &str, pos: [i32; 3]) -> Result<bool> {
        Ok(self.identities.contains(&(pos, canonical(kind)?)))
    }

    /// Saved entries that have not yet been unpacked by the ticking callback.
    pub(crate) fn pending_saved(&self) -> Option<&[SavedTick]> {
        self.pending.as_deref()
    }

    /// Scheduled heap entries without unpacking saved ticks. Heap order must
    /// be retained separately from the scheduler's execution order.
    pub(crate) fn queued_ticks(&self) -> &[ScheduledTick] {
        &self.heap
    }

    /// Identity membership may differ from the remaining heap when saved
    /// duplicate ticks have already been polled. Keep that distinction when
    /// comparing this container with a live session.
    pub(crate) fn identities(&self) -> &BTreeSet<([i32; 3], String)> {
        &self.identities
    }

    /// A duplicate is ignored even if the old tick is still pending.
    pub fn schedule(&mut self, mut tick: ScheduledTick) -> Result<bool> {
        Self::validate(self.chunk, tick.position, tick.priority)?;
        tick.kind = canonical(&tick.kind)?;
        if !self.identities.insert((tick.position, tick.kind.clone())) {
            return Ok(false);
        }
        self.push(tick);
        Ok(true)
    }

    /// Activate pending ticks at the supplied world time, preserving Java's
    /// negative sub-tick order. New postprocessing ticks are already queued.
    pub fn unpack(&mut self, time: i64) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let count = pending.len() as i64;
        for (index, tick) in pending.into_iter().enumerate() {
            self.push(ScheduledTick {
                kind: tick.kind,
                position: tick.position,
                trigger: time.wrapping_add(i64::from(tick.delay)),
                priority: tick.priority,
                sub_tick: index as i64 - count,
            });
        }
    }

    pub fn peek(&self) -> Option<&ScheduledTick> {
        self.heap.first()
    }

    pub fn poll(&mut self) -> Option<ScheduledTick> {
        let last = self.heap.pop()?;
        let result = if self.heap.is_empty() {
            last
        } else {
            let result = std::mem::replace(&mut self.heap[0], last);
            let mut parent = 0;
            loop {
                let left = parent * 2 + 1;
                if left >= self.heap.len() {
                    break;
                }
                let right = left + 1;
                let child = if right < self.heap.len()
                    && compare(&self.heap[right], &self.heap[left]).is_lt()
                {
                    right
                } else {
                    left
                };
                if !compare(&self.heap[child], &self.heap[parent]).is_lt() {
                    break;
                }
                self.heap.swap(parent, child);
                parent = child;
            }
            result
        };
        self.identities
            .remove(&(result.position, result.kind.clone()));
        Some(result)
    }

    /// Java writes pending entries first, then queued entries stably sorted by
    /// sub-tick order, using signed wrapping subtraction and narrowing to i32.
    pub fn pack(&self, time: i64) -> Vec<SavedTick> {
        let mut saved = self.pending.clone().unwrap_or_default();
        let mut queued: Vec<_> = self.heap.iter().collect();
        queued.sort_by_key(|tick| tick.sub_tick);
        saved.extend(queued.into_iter().map(|tick| SavedTick {
            kind: tick.kind.clone(),
            position: tick.position,
            delay: tick.trigger.wrapping_sub(time) as i32,
            priority: tick.priority,
        }));
        saved
    }

    /// Snapshot Java's queue after pending entries are unpacked at `time`.
    /// Draining a clone preserves the queue's tie behavior without changing
    /// the original container or collapsing duplicate saved entries.
    pub fn activated(&self, time: i64) -> Vec<ScheduledTick> {
        let mut copy = self.clone();
        copy.unpack(time);
        let mut result = Vec::with_capacity(copy.heap.len());
        while let Some(tick) = copy.poll() {
            result.push(tick);
        }
        result
    }

    fn push(&mut self, tick: ScheduledTick) {
        self.heap.push(tick);
        let mut child = self.heap.len() - 1;
        while child > 0 {
            let parent = (child - 1) / 2;
            if !compare(&self.heap[child], &self.heap[parent]).is_lt() {
                break;
            }
            self.heap.swap(child, parent);
            child = parent;
        }
    }
}

/// Tick containers for the converted chunk, kept separate by registry.
#[derive(Clone, Eq, PartialEq)]
pub struct ConvertedChunkTicks {
    pub blocks: ChunkTicks,
    pub fluids: ChunkTicks,
}

impl ConvertedChunkTicks {
    fn validate_pristine(&self, pos: ChunkPos) -> Result<()> {
        for ticks in [&self.blocks, &self.fluids] {
            ensure!(
                ticks.chunk == pos,
                "tick container belongs to another chunk"
            );
            let pending = ticks
                .pending
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("generated tick container is already activated"))?;
            ensure!(
                ticks.heap.is_empty() && *ticks == ChunkTicks::from_saved(pos, pending.clone())?,
                "generated tick container has unrecorded changes"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TickRegistry {
    Block,
    Fluid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScheduleOutcome {
    Added,
    Duplicate,
    MissingChunk,
}

/// A world-generation region has its own counter; only level callbacks consume
/// the server's shared counter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TickScheduleCounter {
    Level,
    Worldgen,
}

/// One ordered schedule request in a fork of the live level queues.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CapturedTickAttempt {
    pub registry: TickRegistry,
    pub tick: ScheduledTick,
    pub outcome: ScheduleOutcome,
    pub counter: TickScheduleCounter,
}

/// Tick access for an isolated converted region. Level callbacks share the
/// server counter; world-generation requests retain their own region counter.
/// Duplicate and missing-container attempts remain in the recorded history.
#[derive(Clone, Eq, PartialEq)]
pub struct RegionTicks {
    chunks: BTreeMap<ChunkPos, ConvertedChunkTicks>,
    game_time: i64,
    next_sub_tick: i64,
    registration: Vec<ChunkPos>,
    indexes: Option<RegionTickIndexes>,
    live_attempts: Option<Arc<Vec<CapturedTickAttempt>>>,
    generated_replay: Option<GeneratedTickJournal>,
}

#[derive(Clone, Eq, PartialEq)]
struct RegionTickIndexes {
    blocks: super::tick_index::LevelTickIndex,
    fluids: super::tick_index::LevelTickIndex,
}

const GENERATED_JOURNAL_PAGE: usize = 64;

/// A persistent, paged history keeps transactional postprocessing clones
/// bounded: a successful poll copies at most one short tail of operations.
#[derive(Clone, Eq, PartialEq)]
struct GeneratedTickJournal {
    initial: Arc<BTreeMap<ChunkPos, ConvertedChunkTicks>>,
    registration: Arc<[ChunkPos]>,
    start_time: i64,
    start_sub_tick: i64,
    pages: Arc<Vec<Arc<[GeneratedTickOperation]>>>,
    tail: Vec<GeneratedTickOperation>,
}

#[derive(Clone, Eq, PartialEq)]
enum GeneratedTickOperation {
    Register(ChunkPos, Arc<ConvertedChunkTicks>),
    Schedule {
        registry: TickRegistry,
        kind: String,
        position: [i32; 3],
        delay: i32,
        priority: i32,
        worldgen_sub_tick: Option<i64>,
        outcome: ScheduleOutcome,
    },
    Unpack {
        position: ChunkPos,
        pending: bool,
    },
}

/// The original interleaving needed to reconcile a generated replay with the
/// session's typed queues. Initial containers share the immutable journal;
/// dynamic containers and attempts are also shared instead of copied per step.
#[derive(Clone)]
pub(crate) struct ReplayedGeneratedTickHistory {
    pub initial: Arc<BTreeMap<ChunkPos, ConvertedChunkTicks>>,
    pub initial_order: Arc<[ChunkPos]>,
    pub steps: Vec<ReplayedGeneratedTickStep>,
    pub attempts: Arc<Vec<CapturedTickAttempt>>,
    pub first_attempt: usize,
}

#[derive(Clone)]
pub(crate) enum ReplayedGeneratedTickStep {
    InitialRegistration {
        position: ChunkPos,
        had_live_container: bool,
    },
    Registration {
        position: ChunkPos,
        ticks: Arc<ConvertedChunkTicks>,
        had_live_container: bool,
    },
    Schedule {
        attempt: usize,
    },
    Unpack {
        position: ChunkPos,
        pending: bool,
    },
}

impl GeneratedTickJournal {
    fn push(&mut self, operation: GeneratedTickOperation) {
        if self.tail.len() == GENERATED_JOURNAL_PAGE {
            let page: Arc<[GeneratedTickOperation]> = std::mem::take(&mut self.tail).into();
            Arc::make_mut(&mut self.pages).push(page);
        }
        self.tail.push(operation);
    }

    fn operations(&self) -> impl Iterator<Item = &GeneratedTickOperation> {
        self.pages
            .iter()
            .flat_map(|page| page.iter())
            .chain(&self.tail)
    }
}

/// The activated queues of one converted chunk in Java's poll order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivatedChunkTicks {
    pub blocks: Vec<ScheduledTick>,
    pub fluids: Vec<ScheduledTick>,
}

/// A detached view retaining absolute triggers and the shared sub-tick counter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivatedRegionTicks {
    pub game_time: i64,
    pub next_sub_tick: i64,
    pub chunks: BTreeMap<ChunkPos, ActivatedChunkTicks>,
}

/// Detached, activated containers for one registry. The caller supplies the
/// level scheduler's container traversal order on every collection; that order
/// matters when two container heads compare equal.
#[derive(Clone, Eq, PartialEq)]
pub struct ActiveRegionQueue {
    chunks: BTreeMap<ChunkPos, Arc<ChunkTicks>>,
}

/// Activated containers and the stateful Java-order index of their next ticks.
#[derive(Clone, Eq, PartialEq)]
pub struct IndexedRegionQueue {
    queue: ActiveRegionQueue,
    index: super::tick_index::LevelTickIndex,
    registration: Vec<ChunkPos>,
}

impl Default for IndexedRegionQueue {
    fn default() -> Self {
        Self {
            queue: ActiveRegionQueue {
                chunks: BTreeMap::new(),
            },
            index: super::tick_index::LevelTickIndex::default(),
            registration: Vec::new(),
        }
    }
}

impl ActiveRegionQueue {
    fn compare_heads(&self, left: ChunkPos, right: ChunkPos) -> Ordering {
        let a = self.chunks[&left]
            .peek()
            .expect("queued container has a head");
        let b = self.chunks[&right]
            .peek()
            .expect("queued container has a head");
        (a.priority, a.sub_tick).cmp(&(b.priority, b.sub_tick))
    }

    fn push_container(&self, heap: &mut Vec<ChunkPos>, chunk: ChunkPos) {
        heap.push(chunk);
        let mut child = heap.len() - 1;
        while child > 0 {
            let parent = (child - 1) / 2;
            if !self.compare_heads(heap[child], heap[parent]).is_lt() {
                break;
            }
            heap.swap(child, parent);
            child = parent;
        }
    }

    fn pop_container(&self, heap: &mut Vec<ChunkPos>) -> Option<ChunkPos> {
        let last = heap.pop()?;
        if heap.is_empty() {
            return Some(last);
        }
        let result = std::mem::replace(&mut heap[0], last);
        let mut parent = 0;
        loop {
            let left = parent * 2 + 1;
            if left >= heap.len() {
                break;
            }
            let right = left + 1;
            let child = if right < heap.len() && self.compare_heads(heap[right], heap[left]).is_lt()
            {
                right
            } else {
                left
            };
            if !self.compare_heads(heap[child], heap[parent]).is_lt() {
                break;
            }
            heap.swap(parent, child);
            parent = child;
        }
        Some(result)
    }

    /// Collect at most `limit` due ticks before executing any callbacks.
    /// `traversal` lists tickable containers in the scheduler's map iteration
    /// order. Omitted chunks are not tickable and keep their queued ticks.
    pub fn collect_due(
        &mut self,
        traversal: &[ChunkPos],
        time: i64,
        limit: usize,
    ) -> Result<Vec<ScheduledTick>> {
        let mut seen = BTreeSet::new();
        for pos in traversal {
            ensure!(self.chunks.contains_key(pos), "unknown tick container");
            ensure!(seen.insert(*pos), "duplicate tick container");
        }
        Ok(self.collect_validated(traversal, time, limit).0)
    }

    fn collect_validated(
        &mut self,
        traversal: &[ChunkPos],
        time: i64,
        limit: usize,
    ) -> (Vec<ScheduledTick>, Vec<(ChunkPos, i64)>) {
        let mut heap = Vec::new();
        for &pos in traversal {
            if self.chunks[&pos]
                .peek()
                .is_some_and(|tick| tick.trigger <= time)
            {
                self.push_container(&mut heap, pos);
            }
        }
        let mut collected = Vec::new();
        let mut reschedule = Vec::new();
        while collected.len() < limit {
            let Some(pos) = self.pop_container(&mut heap) else {
                break;
            };
            collected.push(
                Arc::make_mut(self.chunks.get_mut(&pos).unwrap())
                    .poll()
                    .unwrap(),
            );
            while collected.len() < limit {
                let Some(next) = self.chunks[&pos].peek() else {
                    break;
                };
                if next.trigger > time {
                    break;
                }
                if let Some(&other) = heap.first() {
                    let other = self.chunks[&other].peek().unwrap();
                    if (next.priority, next.sub_tick) > (other.priority, other.sub_tick) {
                        break;
                    }
                }
                collected.push(
                    Arc::make_mut(self.chunks.get_mut(&pos).unwrap())
                        .poll()
                        .unwrap(),
                );
            }
            if let Some(next) = self.chunks[&pos].peek() {
                if collected.len() < limit && next.trigger <= time {
                    self.push_container(&mut heap, pos);
                } else {
                    reschedule.push((pos, next.trigger));
                }
            }
        }
        // Java iterates PriorityQueue's backing array here; it does not poll
        // the heap. This order affects the hash index on the next game tick.
        for pos in heap {
            reschedule.push((pos, self.chunks[&pos].peek().unwrap().trigger));
        }
        (collected, reschedule)
    }

    /// Schedule after collection or execution, as with LevelTicks.schedule.
    pub fn schedule(&mut self, tick: ScheduledTick) -> Result<ScheduleOutcome> {
        let pos = ChunkPos {
            x: tick.position[0].div_euclid(16),
            z: tick.position[2].div_euclid(16),
        };
        let Some(chunk) = self.chunks.get_mut(&pos) else {
            return Ok(ScheduleOutcome::MissingChunk);
        };
        Ok(if Arc::make_mut(chunk).schedule(tick)? {
            ScheduleOutcome::Added
        } else {
            ScheduleOutcome::Duplicate
        })
    }
}

impl IndexedRegionQueue {
    /// Register or replace a chunk's container, retaining the Java index's
    /// registration history. Pending saved ticks are activated separately.
    pub fn add_container(
        &mut self,
        pos: ChunkPos,
        ticks: ChunkTicks,
    ) -> Result<Option<ChunkTicks>> {
        ensure!(
            ticks.chunk == pos,
            "tick container belongs to another chunk"
        );
        if let Some(head) = ticks.peek() {
            self.index.insert(pos, head.trigger);
        }
        let previous = self.queue.chunks.insert(pos, Arc::new(ticks));
        if previous.is_none() {
            self.registration.push(pos);
        }
        Ok(previous.map(Arc::unwrap_or_clone))
    }

    /// Unpack the registered container's pending ticks at level time.
    pub fn unpack_container(&mut self, pos: ChunkPos, time: i64) -> Result<()> {
        let ticks = self
            .queue
            .chunks
            .get_mut(&pos)
            .ok_or_else(|| anyhow::anyhow!("tick container is not registered"))?;
        let ticks = Arc::make_mut(ticks);
        let before = ticks.peek().map(tick_order);
        ticks.unpack(time);
        let after = ticks.peek().map(tick_order);
        if after != before
            && let Some(head) = after
        {
            self.index.insert(pos, head.0);
        }
        Ok(())
    }

    /// Detach a container and its index entry when a chunk leaves the level.
    pub fn remove_container(&mut self, pos: ChunkPos) -> Option<ChunkTicks> {
        self.index.remove(pos);
        let removed = self.queue.chunks.remove(&pos);
        if removed.is_some() {
            self.registration.retain(|&position| position != pos);
        }
        removed.map(Arc::unwrap_or_clone)
    }

    pub fn container(&self, pos: ChunkPos) -> Option<&ChunkTicks> {
        self.queue.chunks.get(&pos).map(Arc::as_ref)
    }

    /// Order in which currently registered containers were attached.
    pub fn registration_order(&self) -> &[ChunkPos] {
        &self.registration
    }

    /// Collect due ticks in Java's container-map and intra-tick order.
    pub fn collect_due(
        &mut self,
        time: i64,
        limit: usize,
        mut tickable: impl FnMut(ChunkPos) -> bool,
    ) -> Vec<ScheduledTick> {
        use super::tick_index::DueEntryAction;
        let queue = &self.queue;
        let traversal = self.index.inspect_due(time, |pos| {
            let Some(head) = queue.chunks.get(&pos).and_then(|ticks| ticks.peek()) else {
                return DueEntryAction::Remove;
            };
            if head.trigger > time {
                DueEntryAction::Update(head.trigger)
            } else if tickable(pos) {
                DueEntryAction::Take
            } else {
                DueEntryAction::Keep
            }
        });
        let (ticks, reschedule) = self.queue.collect_validated(&traversal, time, limit);
        for (pos, trigger) in reschedule {
            self.index.insert(pos, trigger);
        }
        ticks
    }

    /// Update the index only when scheduling changes a container's head.
    pub fn schedule(&mut self, tick: ScheduledTick) -> Result<ScheduleOutcome> {
        let pos = ChunkPos {
            x: tick.position[0].div_euclid(16),
            z: tick.position[2].div_euclid(16),
        };
        let before = self
            .queue
            .chunks
            .get(&pos)
            .and_then(|ticks| ticks.peek())
            .map(tick_order);
        let outcome = self.queue.schedule(tick)?;
        if outcome == ScheduleOutcome::Added {
            let after = self.queue.chunks[&pos].peek().map(tick_order);
            if after != before {
                self.index
                    .insert(pos, after.expect("added tick has a head").0);
            }
        }
        Ok(outcome)
    }
}

impl RegionTicks {
    pub fn new(
        chunks: BTreeMap<ChunkPos, ConvertedChunkTicks>,
        game_time: i64,
        next_sub_tick: i64,
    ) -> Result<Self> {
        let registration: Vec<_> = chunks.keys().copied().collect();
        Self::new_ordered(chunks, game_time, next_sub_tick, &registration)
    }

    /// Register converted containers in the supplied level registration order.
    pub fn new_ordered(
        chunks: BTreeMap<ChunkPos, ConvertedChunkTicks>,
        game_time: i64,
        next_sub_tick: i64,
        registration: &[ChunkPos],
    ) -> Result<Self> {
        for (pos, ticks) in &chunks {
            ensure!(
                ticks.blocks.chunk == *pos && ticks.fluids.chunk == *pos,
                "tick container belongs to another chunk"
            );
        }
        let mut seen = BTreeSet::new();
        let mut indexes = RegionTickIndexes {
            blocks: super::tick_index::LevelTickIndex::default(),
            fluids: super::tick_index::LevelTickIndex::default(),
        };
        for &pos in registration {
            ensure!(seen.insert(pos), "duplicate tick container registration");
            let ticks = chunks
                .get(&pos)
                .ok_or_else(|| anyhow::anyhow!("unknown tick container registration"))?;
            if let Some(head) = ticks.blocks.peek() {
                indexes.blocks.insert(pos, head.trigger);
            }
            if let Some(head) = ticks.fluids.peek() {
                indexes.fluids.insert(pos, head.trigger);
            }
        }
        ensure!(
            seen.len() == chunks.len(),
            "missing tick container registration"
        );
        Ok(Self {
            chunks,
            game_time,
            next_sub_tick,
            registration: registration.to_vec(),
            indexes: Some(indexes),
            live_attempts: None,
            generated_replay: None,
        })
    }

    /// Fork the actual level queues without rebuilding their hash-index
    /// histories or prematurely unpacking any saved chunk ticks. This should
    /// run on a worker thread; the caller must recheck its live capture.
    pub(crate) fn from_indexed_queues(
        blocks: &IndexedRegionQueue,
        fluids: &IndexedRegionQueue,
        game_time: i64,
        next_sub_tick: i64,
    ) -> Result<Self> {
        ensure!(
            blocks.registration == fluids.registration,
            "block and fluid tick registration orders differ"
        );
        let registration = &blocks.registration;
        ensure!(
            registration.len() == blocks.queue.chunks.len()
                && registration.len() == fluids.queue.chunks.len(),
            "tick registration and containers differ"
        );
        let mut chunks = BTreeMap::new();
        for &pos in registration {
            let block = blocks
                .container(pos)
                .ok_or_else(|| anyhow::anyhow!("block tick container is missing"))?;
            let fluid = fluids
                .container(pos)
                .ok_or_else(|| anyhow::anyhow!("fluid tick container is missing"))?;
            ensure!(
                block.chunk == pos && fluid.chunk == pos,
                "tick container belongs to another chunk"
            );
            ensure!(
                chunks
                    .insert(
                        pos,
                        ConvertedChunkTicks {
                            blocks: block.clone(),
                            fluids: fluid.clone(),
                        },
                    )
                    .is_none(),
                "duplicate tick container registration"
            );
        }
        Ok(Self {
            chunks,
            game_time,
            next_sub_tick,
            registration: registration.clone(),
            indexes: Some(RegionTickIndexes {
                blocks: blocks.index.clone(),
                fluids: fluids.index.clone(),
            }),
            live_attempts: Some(Arc::new(Vec::new())),
            generated_replay: None,
        })
    }

    /// Record converted-container registration, scheduling and activation in
    /// their original order. Enable only before any generated callback runs.
    /// This journal does not establish holder order or authorize publishing.
    pub fn begin_generated_replay(&mut self) -> Result<()> {
        ensure!(
            self.generated_replay.is_none() && self.live_attempts.is_none(),
            "generated tick replay is already active or uses live queues"
        );
        for (&position, ticks) in &self.chunks {
            ticks.validate_pristine(position)?;
        }
        let original = Self::new_ordered(
            self.chunks.clone(),
            self.game_time,
            self.next_sub_tick,
            &self.registration,
        )?;
        ensure!(
            self.indexes == original.indexes,
            "generated tick index already has unrecorded changes"
        );
        self.generated_replay = Some(GeneratedTickJournal {
            initial: Arc::new(self.chunks.clone()),
            registration: self.registration.clone().into(),
            start_time: self.game_time,
            start_sub_tick: self.next_sub_tick,
            pages: Arc::new(Vec::new()),
            tail: Vec::new(),
        });
        Ok(())
    }

    fn replay_generated_operations(
        journal: &GeneratedTickJournal,
        target: &mut Self,
        mut steps: Option<&mut Vec<ReplayedGeneratedTickStep>>,
    ) -> Result<()> {
        for operation in journal.operations() {
            match operation {
                GeneratedTickOperation::Register(position, ticks) => {
                    let had_live_container = target.chunks.contains_key(position);
                    target.register_generated_replay_chunk(*position, ticks.as_ref())?;
                    if let Some(steps) = &mut steps {
                        steps.push(ReplayedGeneratedTickStep::Registration {
                            position: *position,
                            ticks: Arc::clone(ticks),
                            had_live_container,
                        });
                    }
                }
                GeneratedTickOperation::Schedule {
                    registry,
                    kind,
                    position,
                    delay,
                    priority,
                    worldgen_sub_tick,
                    outcome,
                } => {
                    let attempt = target.live_attempts.as_ref().map(|attempts| attempts.len());
                    let actual = if let Some(sub_tick) = worldgen_sub_tick {
                        target.schedule_worldgen(
                            *registry, kind, *position, *delay, *priority, *sub_tick,
                        )?
                    } else {
                        target.schedule(*registry, kind, *position, *delay, *priority)?
                    };
                    ensure!(
                        actual == *outcome,
                        "generated tick schedule outcome changed"
                    );
                    if let Some(steps) = &mut steps {
                        let attempt = attempt.context("live replay attempts are unavailable")?;
                        ensure!(
                            target
                                .live_attempts
                                .as_ref()
                                .is_some_and(|attempts| attempts.len() == attempt + 1),
                            "live replay schedule was not recorded"
                        );
                        steps.push(ReplayedGeneratedTickStep::Schedule { attempt });
                    }
                }
                GeneratedTickOperation::Unpack { position, pending } => {
                    let chunk = target
                        .chunks
                        .get(position)
                        .ok_or_else(|| anyhow::anyhow!("generated tick container is missing"))?;
                    ensure!(
                        chunk.blocks.pending.is_some() == *pending
                            && chunk.fluids.pending.is_some() == *pending,
                        "generated tick activation changed"
                    );
                    target.unpack_chunk(*position)?;
                    if let Some(steps) = &mut steps {
                        steps.push(ReplayedGeneratedTickStep::Unpack {
                            position: *position,
                            pending: *pending,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_generated_replay(&self) -> Result<&GeneratedTickJournal> {
        let journal = self
            .generated_replay
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("generated tick history is unavailable"))?;
        let mut original = Self::new_ordered(
            journal.initial.as_ref().clone(),
            journal.start_time,
            journal.start_sub_tick,
            &journal.registration,
        )?;
        Self::replay_generated_operations(journal, &mut original, None)?;
        ensure!(
            self.game_time == journal.start_time
                && self.next_sub_tick == original.next_sub_tick
                && self.chunks == original.chunks
                && self.registration == original.registration
                && self.indexes == original.indexes,
            "generated tick history does not reproduce the captured region"
        );
        Ok(journal)
    }

    /// Reproduce an isolated generated pass at a later time and shared
    /// counter, checking every schedule outcome. Run this on a worker. The
    /// returned queues still require reconciliation with the live level.
    pub fn rebase_generated(&self, game_time: i64, next_sub_tick: i64) -> Result<Self> {
        let journal = self.validate_generated_replay()?;
        let mut rebased = Self::new_ordered(
            journal.initial.as_ref().clone(),
            game_time,
            next_sub_tick,
            &journal.registration,
        )?;
        Self::replay_generated_operations(journal, &mut rebased, None)?;
        let mut history = journal.clone();
        history.start_time = game_time;
        history.start_sub_tick = next_sub_tick;
        rebased.generated_replay = Some(history);
        Ok(rebased)
    }

    /// Replay the generated registrations and schedules into a captured live
    /// queue fork. A pristine already-registered container may be replaced by
    /// generated pending ticks only when its complete original pending list is
    /// an unchanged prefix. Changed duplicate or missing-container outcomes
    /// fail the entire operation. The caller must still check all live effects
    /// and Java holder ordering before using the result.
    pub(crate) fn replay_generated_on(
        &self,
        mut live: Self,
    ) -> Result<(Self, Arc<ReplayedGeneratedTickHistory>)> {
        let journal = self.validate_generated_replay()?;
        ensure!(
            live.live_attempts.is_some() && live.generated_replay.is_none(),
            "live tick queue capture is required"
        );
        let first_attempt = live
            .live_attempts
            .as_ref()
            .expect("validated live capture")
            .len();
        let mut steps = Vec::new();
        for &position in journal.registration.iter() {
            let ticks = journal
                .initial
                .get(&position)
                .ok_or_else(|| anyhow::anyhow!("initial generated ticks are missing"))?;
            let had_live_container = live.chunks.contains_key(&position);
            live.register_generated_replay_chunk(position, ticks)?;
            steps.push(ReplayedGeneratedTickStep::InitialRegistration {
                position,
                had_live_container,
            });
        }
        Self::replay_generated_operations(journal, &mut live, Some(&mut steps))?;
        let history = Arc::new(ReplayedGeneratedTickHistory {
            initial: Arc::clone(&journal.initial),
            initial_order: Arc::clone(&journal.registration),
            steps,
            attempts: Arc::clone(live.live_attempts.as_ref().expect("validated live capture")),
            first_attempt,
        });
        Ok((live, history))
    }

    fn register_generated_replay_chunk(
        &mut self,
        position: ChunkPos,
        expected: &ConvertedChunkTicks,
    ) -> Result<()> {
        if self.live_attempts.is_some()
            && let Some(existing) = self.chunks.get(&position)
        {
            expected.validate_pristine(position)?;
            existing.validate_pristine(position).with_context(|| {
                format!(
                    "live tick container at ({}, {}) was already changed or activated",
                    position.x, position.z
                )
            })?;
            let retains_pending = |old: &ChunkTicks, new: &ChunkTicks| {
                old.pending
                    .as_deref()
                    .zip(new.pending.as_deref())
                    .is_some_and(|(old, new)| new.starts_with(old))
            };
            ensure!(
                retains_pending(&existing.blocks, &expected.blocks)
                    && retains_pending(&existing.fluids, &expected.fluids),
                "generated ticks do not preserve the pending live ticks at ({}, {})",
                position.x,
                position.z,
            );
            // Both containers have no active heap. Java addContainer replaces
            // the old pending container without changing its registration or
            // index entry, even when generated proto ticks were appended.
            self.chunks.insert(position, expected.clone());
            return Ok(());
        }
        self.register_chunk(position, expected.clone())
    }

    pub fn chunk(&self, pos: ChunkPos) -> Option<&ConvertedChunkTicks> {
        self.chunks.get(&pos)
    }

    /// Register one newly converted chunk after earlier postprocessing has
    /// already scheduled ticks. Existing containers and the shared sub-tick
    /// counter are preserved. Replacement is rejected because it would discard
    /// their pending ticks and registration history.
    pub fn register_chunk(&mut self, pos: ChunkPos, ticks: ConvertedChunkTicks) -> Result<()> {
        ensure!(
            ticks.blocks.chunk == pos && ticks.fluids.chunk == pos,
            "tick container belongs to another chunk"
        );
        ensure!(
            !self.chunks.contains_key(&pos),
            "tick container is already registered"
        );
        let recorded = if self.generated_replay.is_some() {
            ticks.validate_pristine(pos)?;
            Some(Arc::new(ticks.clone()))
        } else {
            None
        };
        if let Some(indexes) = &mut self.indexes {
            if let Some(head) = ticks.blocks.peek() {
                indexes.blocks.insert(pos, head.trigger);
            }
            if let Some(head) = ticks.fluids.peek() {
                indexes.fluids.insert(pos, head.trigger);
            }
        }
        self.chunks.insert(pos, ticks);
        self.registration.push(pos);
        if let (Some(journal), Some(ticks)) = (&mut self.generated_replay, recorded) {
            journal.push(GeneratedTickOperation::Register(pos, ticks));
        }
        Ok(())
    }

    pub fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut ConvertedChunkTicks> {
        if self.chunks.contains_key(&pos) {
            // Direct edits bypass LevelTicks' onTickAdded callback.
            self.indexes = None;
            self.generated_replay = None;
        }
        self.chunks.get_mut(&pos)
    }

    pub fn registration_order(&self) -> &[ChunkPos] {
        &self.registration
    }

    pub fn next_sub_tick(&self) -> i64 {
        self.next_sub_tick
    }

    /// Attempts made since the live queue fork, in execution order.
    pub(crate) fn live_attempts(&self) -> Option<&[CapturedTickAttempt]> {
        self.live_attempts
            .as_ref()
            .map(|attempts| attempts.as_slice())
    }

    /// World time shared by all schedules in this isolated pass.
    pub fn game_time(&self) -> i64 {
        self.game_time
    }

    /// Unpack both saved containers after this chunk's postprocessing, keeping
    /// the recorded LevelTicks index mutations for subsequent callbacks.
    pub(super) fn unpack_chunk(&mut self, pos: ChunkPos) -> Result<()> {
        let indexes = self
            .indexes
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("tick index history is unavailable"))?;
        let chunk = self
            .chunks
            .get_mut(&pos)
            .ok_or_else(|| anyhow::anyhow!("tick container is missing"))?;
        let pending = match (
            chunk.blocks.pending.is_some(),
            chunk.fluids.pending.is_some(),
        ) {
            (false, false) => false,
            (true, true) => true,
            _ => anyhow::bail!("saved tick containers have inconsistent activation"),
        };
        if !pending {
            if let Some(journal) = &mut self.generated_replay {
                journal.push(GeneratedTickOperation::Unpack {
                    position: pos,
                    pending,
                });
            }
            return Ok(());
        }
        for (ticks, index) in [
            (&mut chunk.blocks, &mut indexes.blocks),
            (&mut chunk.fluids, &mut indexes.fluids),
        ] {
            let before = ticks.peek().map(tick_order);
            ticks.unpack(self.game_time);
            let after = ticks.peek().map(tick_order);
            if after != before
                && let Some(head) = after
            {
                index.insert(pos, head.0);
            }
        }
        if let Some(journal) = &mut self.generated_replay {
            journal.push(GeneratedTickOperation::Unpack {
                position: pos,
                pending,
            });
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn unpack_for_transfer_test(&mut self, pos: ChunkPos) -> Result<()> {
        self.unpack_chunk(pos)
    }

    /// Capture every converted queue as it would look after activation at the
    /// pass's game time. The original pending lists remain untouched.
    pub fn activated_snapshot(&self) -> ActivatedRegionTicks {
        ActivatedRegionTicks {
            game_time: self.game_time,
            next_sub_tick: self.next_sub_tick,
            chunks: self
                .chunks
                .iter()
                .map(|(&pos, ticks)| {
                    (
                        pos,
                        ActivatedChunkTicks {
                            blocks: ticks.blocks.activated(self.game_time),
                            fluids: ticks.fluids.activated(self.game_time),
                        },
                    )
                })
                .collect(),
        }
    }

    /// Clone one registry and unpack its pending ticks at this region's time.
    pub fn activated_queue(&self, registry: TickRegistry) -> ActiveRegionQueue {
        ActiveRegionQueue {
            chunks: self
                .chunks
                .iter()
                .map(|(&pos, ticks)| {
                    let mut ticks = match registry {
                        TickRegistry::Block => ticks.blocks.clone(),
                        TickRegistry::Fluid => ticks.fluids.clone(),
                    };
                    ticks.unpack(self.game_time);
                    (pos, Arc::new(ticks))
                })
                .collect(),
        }
    }

    /// Rebuild an index from the current activated heads in this order. This
    /// discards earlier insertion history; use `captured_indexed_queue` when
    /// reproducing a live level whose registration history was recorded.
    pub fn activated_indexed_queue(
        &self,
        registry: TickRegistry,
        registration: &[ChunkPos],
    ) -> Result<IndexedRegionQueue> {
        let queue = self.activated_queue(registry);
        let mut seen = BTreeSet::new();
        let mut index = super::tick_index::LevelTickIndex::default();
        for &pos in registration {
            ensure!(seen.insert(pos), "duplicate tick container registration");
            let ticks = queue
                .chunks
                .get(&pos)
                .ok_or_else(|| anyhow::anyhow!("unknown tick container registration"))?;
            if let Some(tick) = ticks.peek() {
                index.insert(pos, tick.trigger);
            }
        }
        ensure!(
            seen.len() == queue.chunks.len(),
            "missing tick container registration"
        );
        Ok(IndexedRegionQueue {
            queue,
            index,
            registration: registration.to_vec(),
        })
    }

    /// Activate a clone while retaining the actual recorded index mutations.
    /// The order is the caller's real sequence of chunk activation events.
    pub fn captured_indexed_queue(
        &self,
        registry: TickRegistry,
        activation: &[ChunkPos],
    ) -> Result<IndexedRegionQueue> {
        ensure!(
            activation.len() == self.chunks.len(),
            "missing tick container activation"
        );
        self.captured_indexed_queue_for(registry, activation)
    }

    /// Retain the recorded index while activating only currently resident
    /// chunks. Other registered containers keep their pending ticks untouched.
    pub fn captured_indexed_queue_for(
        &self,
        registry: TickRegistry,
        activation: &[ChunkPos],
    ) -> Result<IndexedRegionQueue> {
        let indexes = self
            .indexes
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("tick index history was invalidated by direct edits"))?;
        let mut seen = BTreeSet::new();
        for pos in activation {
            ensure!(
                self.chunks.contains_key(pos),
                "unknown tick container activation"
            );
            ensure!(seen.insert(*pos), "duplicate tick container activation");
        }
        let chunks = self
            .chunks
            .iter()
            .map(|(&pos, ticks)| {
                (
                    pos,
                    Arc::new(match registry {
                        TickRegistry::Block => ticks.blocks.clone(),
                        TickRegistry::Fluid => ticks.fluids.clone(),
                    }),
                )
            })
            .collect();
        let index = match registry {
            TickRegistry::Block => indexes.blocks.clone(),
            TickRegistry::Fluid => indexes.fluids.clone(),
        };
        let mut queue = IndexedRegionQueue {
            queue: ActiveRegionQueue { chunks },
            index,
            registration: self.registration.clone(),
        };
        for &pos in activation {
            queue.unpack_container(pos, self.game_time)?;
        }
        Ok(queue)
    }

    /// Match LevelAccessor.createTick followed by LevelTicks.schedule. A
    /// missing container discards the tick in Java; the outcome lets callers
    /// track that event while retaining the consumed sub-tick number.
    pub fn schedule(
        &mut self,
        registry: TickRegistry,
        kind: &str,
        position: [i32; 3],
        delay: i32,
        priority: i32,
    ) -> Result<ScheduleOutcome> {
        self.schedule_inner(registry, kind, position, delay, priority, None)
    }

    /// WorldGenRegion.createTick uses its own counter, even when the target
    /// is a converted LevelChunk. The caller supplies the region's sub-tick;
    /// scheduling must not advance the server-level counter.
    pub(crate) fn schedule_worldgen(
        &mut self,
        registry: TickRegistry,
        kind: &str,
        position: [i32; 3],
        delay: i32,
        priority: i32,
        sub_tick: i64,
    ) -> Result<ScheduleOutcome> {
        self.schedule_inner(registry, kind, position, delay, priority, Some(sub_tick))
    }

    fn schedule_inner(
        &mut self,
        registry: TickRegistry,
        kind: &str,
        position: [i32; 3],
        delay: i32,
        priority: i32,
        worldgen_sub_tick: Option<i64>,
    ) -> Result<ScheduleOutcome> {
        let kind = canonical(kind)?;
        ensure!((-3..=3).contains(&priority), "invalid tick priority");
        let sub_tick = if let Some(sub_tick) = worldgen_sub_tick {
            sub_tick
        } else {
            let sub_tick = self.next_sub_tick;
            self.next_sub_tick = self.next_sub_tick.wrapping_add(1);
            sub_tick
        };
        let tick = ScheduledTick {
            kind,
            position,
            trigger: self.game_time.wrapping_add(i64::from(delay)),
            priority,
            sub_tick,
        };
        let recorded = self.live_attempts.as_ref().map(|_| tick.clone());
        let generated_kind = self.generated_replay.as_ref().map(|_| tick.kind.clone());
        let pos = ChunkPos {
            x: position[0].div_euclid(16),
            z: position[2].div_euclid(16),
        };
        let outcome = if let Some(chunk) = self.chunks.get_mut(&pos) {
            let ticks = match registry {
                TickRegistry::Block => &mut chunk.blocks,
                TickRegistry::Fluid => &mut chunk.fluids,
            };
            let before = ticks.peek().map(tick_order);
            let added = ticks.schedule(tick)?;
            let after = ticks.peek().map(tick_order);
            if added
                && after != before
                && let Some(head) = after
                && let Some(indexes) = &mut self.indexes
            {
                match registry {
                    TickRegistry::Block => indexes.blocks.insert(pos, head.0),
                    TickRegistry::Fluid => indexes.fluids.insert(pos, head.0),
                }
            }
            if added {
                ScheduleOutcome::Added
            } else {
                ScheduleOutcome::Duplicate
            }
        } else {
            ScheduleOutcome::MissingChunk
        };
        if let (Some(attempts), Some(tick)) = (&mut self.live_attempts, recorded) {
            Arc::make_mut(attempts).push(CapturedTickAttempt {
                registry,
                tick,
                outcome,
                counter: if worldgen_sub_tick.is_some() {
                    TickScheduleCounter::Worldgen
                } else {
                    TickScheduleCounter::Level
                },
            });
        }
        if let (Some(journal), Some(kind)) = (&mut self.generated_replay, generated_kind) {
            journal.push(GeneratedTickOperation::Schedule {
                registry,
                kind,
                position,
                delay,
                priority,
                worldgen_sub_tick,
                outcome,
            });
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod live_capture_tests {
    use super::*;

    fn generated_replay_case(time: i64, counter: i64, journal: bool) -> Result<RegionTicks> {
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let converted = |position, saved: Vec<SavedTick>| -> Result<ConvertedChunkTicks> {
            Ok(ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(position, saved)?,
                fluids: ChunkTicks::from_saved(position, vec![])?,
            })
        };
        let saved = |kind: &str, position: [i32; 3]| SavedTick {
            kind: kind.into(),
            position,
            delay: 3,
            priority: 0,
        };
        let mut region = RegionTicks::new_ordered(
            BTreeMap::from([(first, converted(first, vec![saved("sand", [1, 4, 1])])?)]),
            time,
            counter,
            &[first],
        )?;
        if journal {
            region.begin_generated_replay()?;
        }
        assert_eq!(
            region.schedule(TickRegistry::Block, "sand", [1, 4, 1], 4, 0)?,
            ScheduleOutcome::Duplicate
        );
        assert_eq!(
            region.schedule(TickRegistry::Fluid, "water", [2, 4, 1], 5, 0)?,
            ScheduleOutcome::Added
        );
        assert_eq!(
            region.schedule(TickRegistry::Block, "gravel", [17, 4, 1], 2, 0)?,
            ScheduleOutcome::MissingChunk
        );
        region.register_chunk(
            second,
            converted(second, vec![saved("gravel", [17, 4, 1])])?,
        )?;
        assert_eq!(
            region.schedule(TickRegistry::Block, "gravel", [17, 4, 1], 2, 0)?,
            ScheduleOutcome::Duplicate
        );
        region.unpack_chunk(first)?;
        region.unpack_chunk(first)?;
        for y in 0..140 {
            assert_eq!(
                region.schedule(TickRegistry::Block, "stone", [3, y, 1], y % 7, y % 7 - 3)?,
                ScheduleOutcome::Added
            );
        }
        region.unpack_chunk(second)?;
        Ok(region)
    }

    #[test]
    fn generated_replay_rebases_registration_schedules_and_activation() -> Result<()> {
        let original = generated_replay_case(100, i64::MAX - 3, true)?;
        let snapshot = original.activated_snapshot();
        let rebased = original.rebase_generated(220, 700)?;
        let direct = generated_replay_case(220, 700, false)?;
        assert_eq!(rebased.activated_snapshot(), direct.activated_snapshot());
        assert!(rebased.indexes == direct.indexes);
        assert_eq!(rebased.registration_order(), direct.registration_order());
        assert_eq!(original.activated_snapshot(), snapshot);
        let again = rebased.rebase_generated(-10, i64::MAX - 2)?;
        let direct = generated_replay_case(-10, i64::MAX - 2, false)?;
        assert_eq!(again.activated_snapshot(), direct.activated_snapshot());
        assert!(again.indexes == direct.indexes);

        let mut changed = original.clone();
        changed.chunk_mut(ChunkPos { x: 0, z: 0 }).unwrap();
        assert!(changed.rebase_generated(220, 700).is_err());
        assert_eq!(original.activated_snapshot(), snapshot);
        Ok(())
    }

    #[test]
    fn generated_replay_preserves_worldgen_and_level_tick_counters() -> Result<()> {
        let pos = ChunkPos { x: 0, z: 0 };
        let ticks = ConvertedChunkTicks {
            blocks: ChunkTicks::from_saved(pos, vec![])?,
            fluids: ChunkTicks::from_saved(pos, vec![])?,
        };
        let mut original = RegionTicks::new(BTreeMap::from([(pos, ticks)]), 100, 700)?;
        original.begin_generated_replay()?;
        assert_eq!(
            original.schedule_worldgen(TickRegistry::Block, "sand", [1, 3, 1], 2, 0, 1)?,
            ScheduleOutcome::Added
        );
        assert_eq!(
            original.schedule_worldgen(TickRegistry::Block, "sand", [1, 3, 1], 9, 0, 2)?,
            ScheduleOutcome::Duplicate
        );
        assert_eq!(original.next_sub_tick(), 700);
        original.schedule(TickRegistry::Fluid, "water", [2, 3, 1], 5, 0)?;
        original.schedule_worldgen(TickRegistry::Block, "stone", [3, 3, 1], 1, 0, 3)?;
        assert_eq!(original.next_sub_tick(), 701);

        let rebased = original.rebase_generated(200, 900)?;
        assert_eq!(rebased.next_sub_tick(), 901);
        let blocks = &rebased.activated_snapshot().chunks[&pos].blocks;
        assert_eq!(
            blocks
                .iter()
                .map(|tick| (tick.trigger, tick.sub_tick))
                .collect::<Vec<_>>(),
            [(201, 3), (202, 1)]
        );
        let blocks = IndexedRegionQueue::default();
        let fluids = IndexedRegionQueue::default();
        let live = RegionTicks::from_indexed_queues(&blocks, &fluids, 500, 300)?;
        let (replayed, history) = original.replay_generated_on(live)?;
        assert_eq!(replayed.next_sub_tick(), 301);
        assert_eq!(
            history
                .attempts
                .iter()
                .map(|entry| (entry.counter, entry.tick.sub_tick))
                .collect::<Vec<_>>(),
            [
                (TickScheduleCounter::Worldgen, 1),
                (TickScheduleCounter::Worldgen, 2),
                (TickScheduleCounter::Level, 300),
                (TickScheduleCounter::Worldgen, 3),
            ]
        );
        assert_eq!(history.attempts[1].outcome, ScheduleOutcome::Duplicate);
        Ok(())
    }

    #[test]
    fn generated_replay_against_live_queues_rejects_changed_outcomes() -> Result<()> {
        let original = generated_replay_case(100, 10, true)?;
        let unrelated = ChunkPos { x: 4, z: 0 };
        let mut blocks = IndexedRegionQueue::default();
        let mut fluids = IndexedRegionQueue::default();
        for queue in [&mut blocks, &mut fluids] {
            queue.add_container(unrelated, ChunkTicks::from_saved(unrelated, vec![])?)?;
        }
        let live = RegionTicks::from_indexed_queues(&blocks, &fluids, 500, 250)?;
        let (replayed, _) = original.replay_generated_on(live)?;
        assert_eq!(replayed.game_time(), 500);
        assert_eq!(replayed.next_sub_tick(), 250 + 144);
        assert_eq!(
            replayed.registration_order(),
            &[unrelated, ChunkPos { x: 0, z: 0 }, ChunkPos { x: 1, z: 0 }]
        );
        assert!(blocks.container(unrelated).unwrap().is_empty());
        assert!(fluids.container(unrelated).unwrap().is_empty());

        // A captured saved protochunk may already have its exact pending
        // container in the live index. Keep that registration and its index
        // history instead of rejecting the whole generated pass.
        let first = ChunkPos { x: 0, z: 0 };
        let saved = original.generated_replay.as_ref().unwrap().initial[&first].clone();
        blocks.add_container(first, saved.blocks.clone())?;
        fluids.add_container(first, saved.fluids.clone())?;
        let live = RegionTicks::from_indexed_queues(&blocks, &fluids, 500, 250)?;
        let (reused, _) = original.replay_generated_on(live)?;
        assert_eq!(reused.activated_snapshot(), replayed.activated_snapshot());
        assert!(reused.indexes == replayed.indexes);
        assert_eq!(reused.registration_order(), replayed.registration_order());
        assert!(blocks.container(first).unwrap() == &saved.blocks);
        assert!(fluids.container(first).unwrap() == &saved.fluids);

        let mut changed = saved.blocks.clone();
        changed.schedule(ScheduledTick {
            kind: "minecraft:stone".into(),
            position: [4, 4, 1],
            trigger: 501,
            priority: 0,
            sub_tick: 249,
        })?;
        blocks.add_container(first, changed)?;
        let live = RegionTicks::from_indexed_queues(&blocks, &fluids, 500, 250)?;
        assert!(original.replay_generated_on(live).is_err());
        blocks.add_container(first, saved.blocks)?;

        let conflicting = ChunkPos { x: 1, z: 0 };
        for queue in [&mut blocks, &mut fluids] {
            queue.add_container(conflicting, ChunkTicks::from_saved(conflicting, vec![])?)?;
        }
        let live = RegionTicks::from_indexed_queues(&blocks, &fluids, 500, 250)?;
        assert!(original.replay_generated_on(live).is_err());
        assert!(blocks.container(conflicting).unwrap().is_empty());
        assert!(fluids.container(conflicting).unwrap().is_empty());
        Ok(())
    }

    #[test]
    fn live_generated_replay_retains_the_interleaved_registration_and_unpack_history() -> Result<()>
    {
        let original = generated_replay_case(100, 10, true)?;
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let journal = original.generated_replay.as_ref().unwrap();
        let saved = &journal.initial[&first];
        let mut blocks = IndexedRegionQueue::default();
        let mut fluids = IndexedRegionQueue::default();
        blocks.add_container(first, saved.blocks.clone())?;
        fluids.add_container(first, saved.fluids.clone())?;
        let mut live = RegionTicks::from_indexed_queues(&blocks, &fluids, 500, i64::MAX - 1)?;
        assert_eq!(
            live.schedule(TickRegistry::Block, "sand", [64, 4, 1], 2, 0)?,
            ScheduleOutcome::MissingChunk
        );
        let (mut replayed, history) = original.replay_generated_on(live)?;
        assert_eq!(history.first_attempt, 1);
        assert!(Arc::ptr_eq(&history.initial, &journal.initial));
        assert!(Arc::ptr_eq(
            &history.attempts,
            replayed.live_attempts.as_ref().unwrap()
        ));
        assert_eq!(history.steps.len(), 149);
        assert!(
            matches!(history.steps[0], ReplayedGeneratedTickStep::InitialRegistration {
            position, had_live_container: true
        } if position == first)
        );
        for (step, expected) in [(1, 1), (2, 2), (3, 3), (5, 4)] {
            assert!(
                matches!(history.steps[step], ReplayedGeneratedTickStep::Schedule { attempt } if attempt == expected)
            );
        }
        match &history.steps[4] {
            ReplayedGeneratedTickStep::Registration {
                position,
                ticks,
                had_live_container,
            } => {
                assert_eq!(*position, second);
                assert!(!had_live_container);
                assert_eq!(
                    ticks.blocks.pending_saved().unwrap()[0].kind,
                    "minecraft:gravel"
                );
            }
            _ => anyhow::bail!("missing dynamic registration"),
        }
        assert!(
            matches!(history.steps[6], ReplayedGeneratedTickStep::Unpack {
            position, pending: true
        } if position == first)
        );
        assert!(
            matches!(history.steps[7], ReplayedGeneratedTickStep::Unpack {
            position, pending: false
        } if position == first)
        );
        assert!(
            matches!(history.steps[148], ReplayedGeneratedTickStep::Unpack {
            position, pending: true
        } if position == second)
        );
        assert_eq!(history.attempts[1].outcome, ScheduleOutcome::Duplicate);
        assert_eq!(history.attempts[2].outcome, ScheduleOutcome::Added);
        assert_eq!(history.attempts[3].outcome, ScheduleOutcome::MissingChunk);
        assert_eq!(history.attempts[1].tick.sub_tick, i64::MAX);
        assert_eq!(history.attempts[2].tick.sub_tick, i64::MIN);
        assert_eq!(history.attempts[2].tick.trigger, 505);

        // Continuing an isolated replay must not alter a history already
        // shared with a transfer prepared on another worker.
        let recorded_attempts = history.attempts.len();
        replayed.schedule(TickRegistry::Block, "sand", [80, 4, 1], 2, 0)?;
        assert_eq!(history.attempts.len(), recorded_attempts);
        assert_eq!(
            replayed.live_attempts().unwrap().len(),
            recorded_attempts + 1
        );
        assert!(!Arc::ptr_eq(
            &history.attempts,
            replayed.live_attempts.as_ref().unwrap()
        ));
        assert!(blocks.container(first).unwrap() == &saved.blocks);
        assert!(fluids.container(first).unwrap() == &saved.fluids);
        Ok(())
    }

    #[test]
    fn generated_replay_keeps_existing_dynamic_registration_order() -> Result<()> {
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let empty = |pos| -> Result<ConvertedChunkTicks> {
            Ok(ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(pos, vec![])?,
                fluids: ChunkTicks::from_saved(pos, vec![])?,
            })
        };
        let mut generated = RegionTicks::new(BTreeMap::from([(first, empty(first)?)]), 100, 2)?;
        generated.begin_generated_replay()?;
        generated.register_chunk(second, empty(second)?)?;
        assert_eq!(
            generated.schedule(TickRegistry::Fluid, "water", [17, 4, 1], 5, 0)?,
            ScheduleOutcome::Added
        );
        generated.unpack_chunk(second)?;

        let mut blocks = IndexedRegionQueue::default();
        let mut fluids = IndexedRegionQueue::default();
        for pos in [second, first] {
            blocks.add_container(pos, ChunkTicks::from_saved(pos, vec![])?)?;
            fluids.add_container(pos, ChunkTicks::from_saved(pos, vec![])?)?;
        }
        let live = RegionTicks::from_indexed_queues(&blocks, &fluids, 200, 10)?;
        let (replayed, _) = generated.replay_generated_on(live)?;
        assert_eq!(replayed.registration_order(), &[second, first]);
        assert_eq!(replayed.next_sub_tick(), 11);
        let tick = replayed.chunk(second).unwrap().fluids.peek().unwrap();
        assert_eq!((tick.trigger, tick.sub_tick), (205, 10));
        assert!(fluids.container(second).unwrap().peek().is_none());
        Ok(())
    }

    #[test]
    fn generated_replay_preserves_saved_ticks_before_appended_proto_ticks() -> Result<()> {
        let pos = ChunkPos { x: 0, z: 0 };
        let old = SavedTick {
            kind: "minecraft:sand".into(),
            position: [1, 4, 1],
            delay: 3,
            priority: 0,
        };
        let added = SavedTick {
            kind: "minecraft:gravel".into(),
            position: [4, 4, 1],
            delay: 0,
            priority: -1,
        };
        let converted = |ticks| -> Result<ConvertedChunkTicks> {
            Ok(ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(pos, ticks)?,
                fluids: ChunkTicks::from_saved(pos, vec![])?,
            })
        };
        let mut generated = RegionTicks::new(
            BTreeMap::from([(pos, converted(vec![old.clone(), added.clone()])?)]),
            100,
            10,
        )?;
        generated.begin_generated_replay()?;
        assert_eq!(
            generated.schedule(TickRegistry::Block, "gravel", [4, 4, 1], 5, 0)?,
            ScheduleOutcome::Duplicate
        );
        generated.unpack_chunk(pos)?;
        let mut blocks = IndexedRegionQueue::default();
        let mut fluids = IndexedRegionQueue::default();
        blocks.add_container(pos, ChunkTicks::from_saved(pos, vec![old.clone()])?)?;
        fluids.add_container(pos, ChunkTicks::from_saved(pos, vec![])?)?;
        let live = RegionTicks::from_indexed_queues(&blocks, &fluids, 200, 20)?;
        let (replayed, _) = generated.replay_generated_on(live)?;
        let active = replayed.activated_snapshot();
        assert_eq!(active.chunks[&pos].blocks.len(), 2);
        assert_eq!(active.chunks[&pos].blocks[0].kind, "minecraft:gravel");
        assert_eq!(active.chunks[&pos].blocks[1].kind, "minecraft:sand");
        assert_eq!(
            blocks.container(pos).unwrap().pending_saved(),
            Some([old.clone()].as_slice())
        );

        blocks.add_container(pos, ChunkTicks::from_saved(pos, vec![added, old])?)?;
        let changed = RegionTicks::from_indexed_queues(&blocks, &fluids, 200, 20)?;
        assert!(generated.replay_generated_on(changed).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_replay_of_registered_containers_matches_java_26_3() -> Result<()> {
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let saved = vec![SavedTick {
            kind: "minecraft:sand".into(),
            position: [1, 4, 1],
            delay: 3,
            priority: 0,
        }];
        let converted = |pos, saved: Vec<SavedTick>| -> Result<ConvertedChunkTicks> {
            Ok(ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(pos, saved)?,
                fluids: ChunkTicks::from_saved(pos, vec![])?,
            })
        };
        let mut generated_saved = saved.clone();
        generated_saved.push(SavedTick {
            kind: "minecraft:gravel".into(),
            position: [4, 4, 1],
            delay: 0,
            priority: -1,
        });
        let mut generated = RegionTicks::new(
            BTreeMap::from([(first, converted(first, generated_saved)?)]),
            100,
            20,
        )?;
        generated.begin_generated_replay()?;
        assert_eq!(
            generated.schedule(TickRegistry::Block, "sand", [1, 4, 1], 4, 0)?,
            ScheduleOutcome::Duplicate
        );
        generated.schedule(TickRegistry::Fluid, "water", [2, 4, 1], 3, 0)?;
        generated.schedule(TickRegistry::Block, "stone", [3, 4, 1], 2, 0)?;
        generated.register_chunk(second, converted(second, vec![])?)?;
        generated.schedule(TickRegistry::Block, "gravel", [17, 4, 1], 4, 0)?;
        generated.schedule(TickRegistry::Fluid, "water", [18, 4, 1], 1, 0)?;
        generated.unpack_chunk(first)?;
        generated.unpack_chunk(second)?;

        let mut blocks = IndexedRegionQueue::default();
        let mut fluids = IndexedRegionQueue::default();
        for pos in [second, first] {
            blocks.add_container(
                pos,
                ChunkTicks::from_saved(pos, if pos == first { saved.clone() } else { vec![] })?,
            )?;
            fluids.add_container(pos, ChunkTicks::from_saved(pos, vec![])?)?;
        }
        let live = RegionTicks::from_indexed_queues(&blocks, &fluids, 220, 700)?;
        let (replayed, _) = generated.replay_generated_on(live)?;
        let mut actual = vec![format!("counter {}", replayed.next_sub_tick())];
        for (label, registry, pos) in [
            ("B0", TickRegistry::Block, first),
            ("B1", TickRegistry::Block, second),
            ("F0", TickRegistry::Fluid, first),
            ("F1", TickRegistry::Fluid, second),
        ] {
            let chunk = replayed.chunk(pos).unwrap();
            let ticks = match registry {
                TickRegistry::Block => &chunk.blocks,
                TickRegistry::Fluid => &chunk.fluids,
            };
            let mut line = label.to_owned();
            for tick in ticks.pack(220) {
                line.push_str(&format!(
                    " {}/{},{},{}/{}/{}",
                    tick.kind,
                    tick.position[0],
                    tick.position[1],
                    tick.position[2],
                    tick.delay,
                    tick.priority
                ));
            }
            actual.push(line);
        }
        for (label, registry) in [("B", TickRegistry::Block), ("F", TickRegistry::Fluid)] {
            let mut queue = replayed.captured_indexed_queue_for(registry, &[])?;
            for tick in queue.collect_due(230, 100, |_| true) {
                actual.push(format!(
                    "{} {}/{},{},{}",
                    label, tick.kind, tick.position[0], tick.position[1], tick.position[2]
                ));
            }
        }
        let java = super::super::postprocessing_world::tests::java_results_with_args(
            "GeneratedLiveTickReplayOracle",
            include_str!("../../tests/java/GeneratedLiveTickReplayOracle.java"),
            &[],
        );
        assert_eq!(actual, java);
        Ok(())
    }

    #[test]
    fn live_capture_records_added_duplicate_and_missing_schedules_in_order() -> Result<()> {
        let center = ChunkPos { x: 0, z: 0 };
        let mut blocks = IndexedRegionQueue::default();
        let mut fluids = IndexedRegionQueue::default();
        blocks.add_container(
            center,
            ChunkTicks::from_saved(
                center,
                vec![SavedTick {
                    kind: "minecraft:sand".into(),
                    position: [1, 4, 1],
                    delay: 8,
                    priority: 0,
                }],
            )?,
        )?;
        fluids.add_container(center, ChunkTicks::from_saved(center, vec![])?)?;
        let mut region = RegionTicks::from_indexed_queues(&blocks, &fluids, 100, i64::MAX - 1)?;
        assert_eq!(
            region.schedule(TickRegistry::Block, "sand", [1, 4, 1], 2, 0)?,
            ScheduleOutcome::Duplicate
        );
        assert_eq!(
            region.schedule(TickRegistry::Fluid, "water", [2, 4, 1], 5, 0)?,
            ScheduleOutcome::Added
        );
        let before_retry = region.clone();
        assert_eq!(
            region.schedule(TickRegistry::Fluid, "water", [2, 4, 1], 7, 0)?,
            ScheduleOutcome::Duplicate
        );
        assert_eq!(
            region.schedule(TickRegistry::Block, "sand", [48, 4, 1], 2, 0)?,
            ScheduleOutcome::MissingChunk
        );
        let attempts = region.live_attempts().unwrap();
        assert_eq!(
            attempts
                .iter()
                .map(|entry| entry.outcome)
                .collect::<Vec<_>>(),
            [
                ScheduleOutcome::Duplicate,
                ScheduleOutcome::Added,
                ScheduleOutcome::Duplicate,
                ScheduleOutcome::MissingChunk,
            ]
        );
        assert_eq!(
            attempts
                .iter()
                .map(|entry| entry.tick.sub_tick)
                .collect::<Vec<_>>(),
            [i64::MAX - 1, i64::MAX, i64::MIN, i64::MIN + 1]
        );
        assert_eq!(attempts[1].tick.kind, "minecraft:water");
        assert_eq!(attempts[1].tick.trigger, 105);
        assert_eq!(region.next_sub_tick(), i64::MIN + 2);
        assert_eq!(before_retry.live_attempts().unwrap().len(), 2);
        assert!(fluids.container(center).unwrap().pack(100).is_empty());
        assert_eq!(blocks.container(center).unwrap().pack(100).len(), 1);
        Ok(())
    }

    #[test]
    fn captured_indexes_keep_registration_and_copy_only_changed_containers() -> Result<()> {
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let mut blocks = IndexedRegionQueue::default();
        let mut fluids = IndexedRegionQueue::default();
        for queue in [&mut blocks, &mut fluids] {
            queue.add_container(first, ChunkTicks::from_saved(first, vec![])?)?;
            queue.add_container(second, ChunkTicks::from_saved(second, vec![])?)?;
        }
        blocks.schedule(ScheduledTick {
            kind: "minecraft:sand".into(),
            position: [1, 4, 1],
            trigger: 107,
            priority: 0,
            sub_tick: 2,
        })?;
        let original = blocks.clone();
        assert!(Arc::ptr_eq(
            &original.queue.chunks[&first],
            &blocks.queue.chunks[&first]
        ));
        assert!(Arc::ptr_eq(
            &original.queue.chunks[&second],
            &blocks.queue.chunks[&second]
        ));
        blocks.schedule(ScheduledTick {
            kind: "minecraft:gravel".into(),
            position: [2, 4, 1],
            trigger: 105,
            priority: 0,
            sub_tick: 3,
        })?;
        assert!(!Arc::ptr_eq(
            &original.queue.chunks[&first],
            &blocks.queue.chunks[&first]
        ));
        assert!(Arc::ptr_eq(
            &original.queue.chunks[&second],
            &blocks.queue.chunks[&second]
        ));
        assert_eq!(original.container(first).unwrap().pack(100).len(), 1);
        assert_eq!(blocks.container(first).unwrap().pack(100).len(), 2);

        let region = RegionTicks::from_indexed_queues(&blocks, &fluids, 100, 4)?;
        assert_eq!(region.registration_order(), &[first, second]);
        let mut actual = region.captured_indexed_queue_for(TickRegistry::Block, &[])?;
        let mut expected = blocks.clone();
        assert_eq!(
            actual.collect_due(110, 10, |_| true),
            expected.collect_due(110, 10, |_| true)
        );
        assert_eq!(blocks.registration_order(), &[first, second]);

        let replaced = blocks.add_container(first, ChunkTicks::from_saved(first, vec![])?)?;
        assert!(replaced.is_some());
        assert_eq!(blocks.registration_order(), &[first, second]);
        blocks.remove_container(first).unwrap();
        blocks.add_container(first, ChunkTicks::from_saved(first, vec![])?)?;
        assert_eq!(blocks.registration_order(), &[second, first]);
        assert!(RegionTicks::from_indexed_queues(&blocks, &fluids, 100, 4).is_err());
        Ok(())
    }
}
