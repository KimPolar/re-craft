//! Bind the world-generation and light dispatchers to live holder levels.
//!
//! A generation task captures its holder; a light task resolves the visible
//! holder when its submit command runs. Each dispatcher remains independently
//! stepped, including its worker runnables and scheduling receipts.

use super::*;
use native_world::generation_light::{
    ChunkDispatchStep, ChunkPriorityLevels, ChunkTaskDispatcher, ChunkTaskPriority, LightQueueTask,
    LightScheduleReceipt, LightTaskReceipt,
};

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
        Ok(self.light.step(&mut PriorityView {
            visible: &holders.visible_holders,
        })?)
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

    pub fn complete_light(&mut self, receipt: LightTaskReceipt) -> Result<()> {
        Ok(self.light.complete(receipt)?)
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
