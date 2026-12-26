//! A manually stepped 26.3 chunk dispatcher for section-light tasks.
//!
//! The owner must step the dispatcher and its worker in the order they actually
//! run. This type does not infer cross-thread ordering or chunk-holder levels.

use std::{
    collections::{HashMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
};

use native_core::chunk_task_queue::ChunkTaskPriorityQueue;

use crate::loaded::ChunkPos;

use super::LightQueueTask;

static NEXT_DISPATCHER_ID: AtomicU64 = AtomicU64::new(0);

fn pack(position: ChunkPos) -> u64 {
    u64::from(position.x as u32) | (u64::from(position.z as u32) << 32)
}

fn unpack(key: u64) -> ChunkPos {
    ChunkPos {
        x: key as u32 as i32,
        z: (key >> 32) as u32 as i32,
    }
}

/// The supplier is read when a submit command runs, not when it is queued.
#[derive(Clone, Copy, Debug)]
pub enum LightPriority {
    Fixed(usize),
    Supplied(u64),
}

/// The owner resolves Java's priority supplier and its level-change consumer.
/// Handles identify the actual supplier/consumer lifetime, not just a position.
pub trait LightPriorityLevels {
    fn get(&mut self, handle: u64) -> Option<usize>;
    fn set(&mut self, handle: u64, level: usize) -> Option<()>;
}

enum Command {
    Reprioritize {
        key: u64,
        handle: u64,
        level: usize,
    },
    Release {
        key: u64,
        clear: bool,
        completion: u64,
    },
    Submit {
        key: u64,
        priority: LightPriority,
        task: LightQueueTask,
    },
    Poll,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LightDispatchError {
    Poisoned,
    MissingPriority,
    InvalidPriority,
    InvalidReceipt,
    SchedulingInProgress,
    ReceiptOverflow,
}

impl std::fmt::Display for LightDispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "light dispatcher: {self:?}")
    }
}

impl std::error::Error for LightDispatchError {}

/// A completion for a single scheduled worker runnable. Once all runnables are
/// scheduled and completed, the dispatcher schedules its next poll.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LightTaskReceipt {
    owner: u64,
    batch: u64,
    index: usize,
}

/// Identifies the dispatcher's still-running loop that schedules a chunk batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LightScheduleReceipt {
    owner: u64,
    batch: u64,
}

pub struct DispatchedLightTask {
    pub task: LightQueueTask,
    pub receipt: LightTaskReceipt,
}

pub enum LightDispatchStep {
    Reprioritized,
    Submitted,
    /// Run this release callback immediately, before the next dispatcher step.
    Released {
        completion: u64,
    },
    /// Enqueue these individual runnables in order, then call
    /// `finish_scheduling`, even if some runnables complete during enqueueing.
    Dispatched {
        position: ChunkPos,
        tasks: Vec<DispatchedLightTask>,
        schedule: LightScheduleReceipt,
    },
    Sleeping,
}

struct Batch {
    remaining: usize,
    done: Vec<bool>,
    scheduled: bool,
}

/// Models dispatcher commands separately from worker execution. A caller must
/// complete a receipt only after its light runnable returns successfully;
/// failed Java runnables leave their future pending and do not request a poll.
pub struct LightTaskDispatcher {
    identity: u64,
    commands: [VecDeque<Command>; 4],
    queue: ChunkTaskPriorityQueue<LightQueueTask>,
    sleeping: bool,
    pending: HashMap<u64, Batch>,
    registering: Option<u64>,
    next_batch: u64,
    failed: bool,
}

impl LightTaskDispatcher {
    pub fn new(priority_levels: usize) -> Self {
        Self {
            identity: NEXT_DISPATCHER_ID
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .expect("light dispatcher identities exhausted"),
            commands: std::array::from_fn(|_| VecDeque::new()),
            queue: ChunkTaskPriorityQueue::new(priority_levels),
            sleeping: true,
            pending: HashMap::new(),
            registering: None,
            next_batch: 0,
            failed: false,
        }
    }

    pub fn submit(
        &mut self,
        position: ChunkPos,
        priority: LightPriority,
        task: LightQueueTask,
    ) -> Result<(), LightDispatchError> {
        self.check()?;
        self.commands[2].push_back(Command::Submit {
            key: pack(position),
            priority,
            task,
        });
        Ok(())
    }

    pub fn reprioritize(
        &mut self,
        position: ChunkPos,
        handle: u64,
        level: usize,
    ) -> Result<(), LightDispatchError> {
        self.check()?;
        self.commands[0].push_back(Command::Reprioritize {
            key: pack(position),
            handle,
            level,
        });
        Ok(())
    }

    pub fn release(
        &mut self,
        position: ChunkPos,
        clear: bool,
        completion: u64,
    ) -> Result<(), LightDispatchError> {
        self.check()?;
        self.commands[1].push_back(Command::Release {
            key: pack(position),
            clear,
            completion,
        });
        Ok(())
    }

    /// `has_work` mirrors the dispatcher's own queues; worker runnables can
    /// remain outstanding even when this returns false.
    pub fn has_work(&self) -> Result<bool, LightDispatchError> {
        self.check()?;
        Ok(self.queue.has_work() || self.commands.iter().any(|queue| !queue.is_empty()))
    }

    pub fn pending_batches(&self) -> Result<usize, LightDispatchError> {
        self.check()?;
        Ok(self.pending.len())
    }

    /// Run one dispatcher command. A missing or invalid priority, failed
    /// consumer, or panic poisons this dispatcher and hides its partial state.
    pub fn step(
        &mut self,
        levels: &mut impl LightPriorityLevels,
    ) -> Result<Option<LightDispatchStep>, LightDispatchError> {
        self.check()?;
        if self.registering.is_some() {
            return Err(LightDispatchError::SchedulingInProgress);
        }
        let Some(command) = self.commands.iter_mut().find_map(VecDeque::pop_front) else {
            return Ok(None);
        };
        self.failed = true;
        let result = match command {
            Command::Reprioritize { key, handle, level } => {
                let old = levels
                    .get(handle)
                    .ok_or(LightDispatchError::MissingPriority)?;
                self.queue
                    .resort(key, old, level)
                    .map_err(|_| LightDispatchError::InvalidPriority)?;
                levels
                    .set(handle, level)
                    .ok_or(LightDispatchError::MissingPriority)?;
                LightDispatchStep::Reprioritized
            }
            Command::Submit {
                key,
                priority,
                task,
            } => {
                let priority = match priority {
                    LightPriority::Fixed(level) => level,
                    LightPriority::Supplied(handle) => levels
                        .get(handle)
                        .ok_or(LightDispatchError::MissingPriority)?,
                };
                self.queue
                    .submit(key, priority, task)
                    .map_err(|_| LightDispatchError::InvalidPriority)?;
                self.wake();
                LightDispatchStep::Submitted
            }
            Command::Release {
                key,
                clear,
                completion,
            } => {
                self.queue.release(key, clear);
                self.wake();
                LightDispatchStep::Released { completion }
            }
            Command::Poll => match self.queue.pop() {
                None => {
                    self.sleeping = true;
                    LightDispatchStep::Sleeping
                }
                Some(batch) => {
                    let id = self.next_batch;
                    self.next_batch = self
                        .next_batch
                        .checked_add(1)
                        .ok_or(LightDispatchError::ReceiptOverflow)?;
                    let count = batch.tasks.len();
                    self.pending.insert(
                        id,
                        Batch {
                            remaining: count,
                            done: vec![false; count],
                            scheduled: false,
                        },
                    );
                    self.registering = Some(id);
                    let tasks = batch
                        .tasks
                        .into_iter()
                        .enumerate()
                        .map(|(index, task)| DispatchedLightTask {
                            task,
                            receipt: LightTaskReceipt {
                                owner: self.identity,
                                batch: id,
                                index,
                            },
                        })
                        .collect();
                    LightDispatchStep::Dispatched {
                        position: unpack(batch.key),
                        tasks,
                        schedule: LightScheduleReceipt {
                            owner: self.identity,
                            batch: id,
                        },
                    }
                }
            },
        };
        self.failed = false;
        Ok(Some(result))
    }

    /// Call after scheduling every runnable of the returned chunk batch on the
    /// worker. Worker runnables may complete while this loop is still running,
    /// but Java attaches its `allOf` callback only after the loop finishes.
    pub fn finish_scheduling(
        &mut self,
        receipt: LightScheduleReceipt,
    ) -> Result<(), LightDispatchError> {
        self.check()?;
        if receipt.owner != self.identity || self.registering != Some(receipt.batch) {
            return Err(LightDispatchError::InvalidReceipt);
        }
        let batch = self
            .pending
            .get_mut(&receipt.batch)
            .ok_or(LightDispatchError::InvalidReceipt)?;
        batch.scheduled = true;
        let done = batch.remaining == 0;
        self.registering = None;
        if done {
            self.pending.remove(&receipt.batch);
            self.commands[3].push_back(Command::Poll);
        }
        Ok(())
    }

    /// Call immediately after a scheduled worker runnable returns normally.
    pub fn complete(&mut self, receipt: LightTaskReceipt) -> Result<(), LightDispatchError> {
        self.check()?;
        if receipt.owner != self.identity {
            return Err(LightDispatchError::InvalidReceipt);
        }
        let batch = self
            .pending
            .get_mut(&receipt.batch)
            .ok_or(LightDispatchError::InvalidReceipt)?;
        let done = batch
            .done
            .get_mut(receipt.index)
            .ok_or(LightDispatchError::InvalidReceipt)?;
        if *done {
            return Err(LightDispatchError::InvalidReceipt);
        }
        *done = true;
        batch.remaining -= 1;
        if batch.remaining == 0 && batch.scheduled {
            self.pending.remove(&receipt.batch);
            self.commands[3].push_back(Command::Poll);
        }
        Ok(())
    }

    fn check(&self) -> Result<(), LightDispatchError> {
        if self.failed {
            Err(LightDispatchError::Poisoned)
        } else {
            Ok(())
        }
    }

    fn wake(&mut self) {
        if self.sleeping {
            self.sleeping = false;
            self.commands[3].push_back(Command::Poll);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generation_light::{
        LightQueueView, QueuedSectionLightTracker, ThreadedSectionLightQueue,
    };

    struct Levels(HashMap<u64, usize>);

    impl LightPriorityLevels for Levels {
        fn get(&mut self, handle: u64) -> Option<usize> {
            self.0.get(&handle).copied()
        }
        fn set(&mut self, handle: u64, level: usize) -> Option<()> {
            *self.0.get_mut(&handle)? = level;
            Some(())
        }
    }

    #[test]
    fn dispatched_tasks_reach_the_light_queue_and_wait_for_the_whole_batch() {
        let a = ChunkPos { x: 0, z: 0 };
        let b = ChunkPos { x: -1, z: 0 };
        let mut levels = Levels(HashMap::from([(1, 3)]));
        let mut dispatcher = LightTaskDispatcher::new(8);
        for id in [11, 12] {
            dispatcher
                .submit(
                    a,
                    LightPriority::Supplied(1),
                    LightQueueTask::PostNotify { completion: id },
                )
                .unwrap();
        }
        dispatcher
            .submit(
                b,
                LightPriority::Fixed(0),
                LightQueueTask::PostNotify { completion: 21 },
            )
            .unwrap();
        dispatcher.reprioritize(a, 1, 2).unwrap();
        assert!(matches!(
            dispatcher.step(&mut levels),
            Ok(Some(LightDispatchStep::Reprioritized))
        ));
        for _ in 0..3 {
            assert!(matches!(
                dispatcher.step(&mut levels),
                Ok(Some(LightDispatchStep::Submitted))
            ));
        }

        let tracker = QueuedSectionLightTracker::fresh(true, true, [a, b]).unwrap();
        let mut light = ThreadedSectionLightQueue::new(tracker);
        let mut callbacks = Vec::new();
        let mut complete = |id, _: LightQueueView<'_>| {
            callbacks.push(id);
            Some(())
        };
        let Some(LightDispatchStep::Dispatched {
            position,
            tasks,
            schedule,
        }) = dispatcher.step(&mut levels).unwrap()
        else {
            panic!("expected a batch")
        };
        assert_eq!(position, b);
        assert_eq!(tasks.len(), 1);
        dispatcher.finish_scheduling(schedule).unwrap();
        for task in tasks {
            light.submit(task.task, &mut complete).unwrap();
            dispatcher.complete(task.receipt).unwrap();
        }
        let Some(LightDispatchStep::Dispatched {
            position,
            tasks,
            schedule,
        }) = dispatcher.step(&mut levels).unwrap()
        else {
            panic!("expected a batch")
        };
        assert_eq!(position, a);
        assert_eq!(tasks.len(), 2);
        dispatcher.finish_scheduling(schedule).unwrap();
        let mut tasks = tasks.into_iter();
        let first = tasks.next().unwrap();
        light.submit(first.task, &mut complete).unwrap();
        dispatcher.complete(first.receipt).unwrap();
        assert_eq!(
            dispatcher.complete(first.receipt),
            Err(LightDispatchError::InvalidReceipt)
        );
        assert!(dispatcher.step(&mut levels).unwrap().is_none());
        let second = tasks.next().unwrap();
        light.submit(second.task, &mut complete).unwrap();
        dispatcher.complete(second.receipt).unwrap();
        assert!(matches!(
            dispatcher.step(&mut levels),
            Ok(Some(LightDispatchStep::Sleeping))
        ));
        assert_eq!(dispatcher.pending_batches(), Ok(0));
        light.run_update(&mut complete).unwrap();
        drop(complete);
        assert_eq!(callbacks, [21, 11, 12]);
    }

    #[test]
    fn missing_priority_poisoning_hides_partial_dispatcher_state() {
        let mut dispatcher = LightTaskDispatcher::new(8);
        dispatcher
            .submit(
                ChunkPos { x: 0, z: 0 },
                LightPriority::Supplied(1),
                LightQueueTask::PostNotify { completion: 3 },
            )
            .unwrap();
        let mut levels = Levels(HashMap::new());
        assert!(matches!(
            dispatcher.step(&mut levels),
            Err(LightDispatchError::MissingPriority)
        ));
        assert_eq!(dispatcher.has_work(), Err(LightDispatchError::Poisoned));
    }

    #[test]
    fn receipt_from_another_dispatcher_cannot_complete_a_matching_batch() {
        let position = ChunkPos { x: 0, z: 0 };
        let mut levels = Levels(HashMap::new());
        let mut first = LightTaskDispatcher::new(8);
        let mut second = LightTaskDispatcher::new(8);
        let mut receipt = |dispatcher: &mut LightTaskDispatcher| {
            dispatcher
                .submit(
                    position,
                    LightPriority::Fixed(0),
                    LightQueueTask::PostNotify { completion: 1 },
                )
                .unwrap();
            assert!(matches!(
                dispatcher.step(&mut levels),
                Ok(Some(LightDispatchStep::Submitted))
            ));
            let Some(LightDispatchStep::Dispatched {
                mut tasks,
                schedule,
                ..
            }) = dispatcher.step(&mut levels).unwrap()
            else {
                panic!("expected a batch");
            };
            dispatcher.finish_scheduling(schedule).unwrap();
            tasks.pop().unwrap().receipt
        };
        let first_receipt = receipt(&mut first);
        let second_receipt = receipt(&mut second);
        assert_eq!(
            second.complete(first_receipt),
            Err(LightDispatchError::InvalidReceipt)
        );
        assert_eq!(second.pending_batches(), Ok(1));
        first.complete(first_receipt).unwrap();
        second.complete(second_receipt).unwrap();
    }

    #[test]
    fn worker_may_finish_before_the_dispatcher_attaches_the_batch_callback() {
        let position = ChunkPos { x: 0, z: 0 };
        let mut levels = Levels(HashMap::new());
        let mut dispatcher = LightTaskDispatcher::new(8);
        for id in 0..2 {
            dispatcher
                .submit(
                    position,
                    LightPriority::Fixed(0),
                    LightQueueTask::PostNotify { completion: id },
                )
                .unwrap();
        }
        for _ in 0..2 {
            dispatcher.step(&mut levels).unwrap();
        }
        let Some(LightDispatchStep::Dispatched {
            tasks, schedule, ..
        }) = dispatcher.step(&mut levels).unwrap()
        else {
            panic!("expected a batch");
        };
        dispatcher.complete(tasks[0].receipt).unwrap();
        dispatcher
            .submit(
                position,
                LightPriority::Fixed(0),
                LightQueueTask::PostNotify { completion: 3 },
            )
            .unwrap();
        dispatcher.complete(tasks[1].receipt).unwrap();
        assert_eq!(dispatcher.pending_batches(), Ok(1));
        assert!(matches!(
            dispatcher.step(&mut levels),
            Err(LightDispatchError::SchedulingInProgress)
        ));
        dispatcher.finish_scheduling(schedule).unwrap();
        assert_eq!(
            dispatcher.finish_scheduling(schedule),
            Err(LightDispatchError::InvalidReceipt)
        );
        assert_eq!(dispatcher.pending_batches(), Ok(0));
        assert!(matches!(
            dispatcher.step(&mut levels),
            Ok(Some(LightDispatchStep::Submitted))
        ));
        assert!(matches!(
            dispatcher.step(&mut levels),
            Ok(Some(LightDispatchStep::Dispatched { .. }))
        ));
    }

    #[test]
    fn automatic_light_update_keeps_dispatcher_waiting_for_the_last_runnable() {
        let position = ChunkPos { x: 0, z: 0 };
        let mut dispatcher = LightTaskDispatcher::new(8);
        for id in 0..1_001 {
            dispatcher
                .submit(
                    position,
                    LightPriority::Fixed(0),
                    LightQueueTask::PostNotify { completion: id },
                )
                .unwrap();
        }
        let mut levels = Levels(HashMap::new());
        for _ in 0..1_001 {
            assert!(matches!(
                dispatcher.step(&mut levels),
                Ok(Some(LightDispatchStep::Submitted))
            ));
        }
        let Some(LightDispatchStep::Dispatched {
            tasks, schedule, ..
        }) = dispatcher.step(&mut levels).unwrap()
        else {
            panic!("expected a chunk batch");
        };
        assert_eq!(tasks.len(), 1_001);
        dispatcher.finish_scheduling(schedule).unwrap();
        let tracker = QueuedSectionLightTracker::fresh(true, true, [position]).unwrap();
        let mut light = ThreadedSectionLightQueue::new(tracker);
        let completed = std::cell::Cell::new(0);
        let mut callback = |_, _: LightQueueView<'_>| {
            completed.set(completed.get() + 1);
            Some(())
        };
        for (index, task) in tasks.into_iter().enumerate() {
            light.submit(task.task, &mut callback).unwrap();
            dispatcher.complete(task.receipt).unwrap();
            if index == 998 {
                assert_eq!(completed.get(), 0);
            } else if index == 999 {
                assert_eq!(completed.get(), 1_000);
                assert_eq!(dispatcher.pending_batches(), Ok(1));
                assert!(dispatcher.step(&mut levels).unwrap().is_none());
            }
        }
        assert_eq!(light.pending_tasks(), 1);
        assert_eq!(dispatcher.pending_batches(), Ok(0));
        assert!(matches!(
            dispatcher.step(&mut levels),
            Ok(Some(LightDispatchStep::Sleeping))
        ));
        light.run_update(&mut callback).unwrap();
        assert_eq!(completed.get(), 1_001);
    }
}
