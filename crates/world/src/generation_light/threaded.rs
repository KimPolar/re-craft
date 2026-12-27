//! The section-light part of Java's threaded light-task executor.

use std::collections::VecDeque;

use crate::loaded::ChunkPos;

use super::{
    LightChannel, QueuedLightEvent, QueuedSectionLightTracker, StoredLightLayer,
    VisibleLightSnapshot,
};

/// `ThreadedLevelLightEngine` runs an update as soon as this many tasks arrive.
pub const THREADED_LIGHT_BATCH_SIZE: usize = 1_000;

/// One task already delivered by the chunk task dispatcher, in its actual
/// execution order. A pre-update task may contain several section operations
/// because Java's initialization runnable registers all of its sections.
pub enum LightQueueTask {
    /// One section operation delivered as one pre-update task.
    PreEvent(QueuedLightEvent),
    /// Several section operations performed by one pre-update task.
    PreUpdate(Vec<QueuedLightEvent>),
    /// The initialization callback sets source enablement from the chunk's
    /// saved-light status, releases retained data, and completes its future.
    PostInitialize {
        position: ChunkPos,
        is_lighted: bool,
        highest_source_y: Option<i32>,
        completion: u64,
    },
    /// A post-update completion with no section-storage changes.
    PostNotify { completion: u64 },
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

/// Replays the section-storage tasks of one consecutive light executor.
/// The caller supplies the dispatch order and every update boundary; this does
/// not infer task priority, block checks, propagation, or live-world history.
/// Post-initialization source heights must match the actual callback time.
pub struct ThreadedSectionLightQueue {
    tracker: QueuedSectionLightTracker,
    tasks: VecDeque<LightQueueTask>,
    post_changes: Vec<QueuedLightEvent>,
    failed: bool,
}

impl ThreadedSectionLightQueue {
    pub fn new(tracker: QueuedSectionLightTracker) -> Self {
        Self {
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
        if self.failed {
            return None;
        }
        self.tracker.cover_chunk_halo(position)
    }

    /// Deliver a task to the consecutive executor. The 1,000th task runs an
    /// update immediately, as Java does. A failed update poisons this queue;
    /// neither it nor its tracker may then be published.
    pub fn submit<F>(&mut self, task: LightQueueTask, complete: &mut F) -> Option<()>
    where
        F: for<'a> FnMut(u64, LightQueueView<'a>) -> Option<()>,
    {
        if self.failed {
            return None;
        }
        self.tasks.push_back(task);
        if self.tasks.len() == THREADED_LIGHT_BATCH_SIZE {
            self.run_update(complete)?;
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
        if self.failed {
            return None;
        }
        self.failed = true;
        let count = self.tasks.len().min(THREADED_LIGHT_BATCH_SIZE);
        let mut before = self.post_changes.clone();
        for task in self.tasks.iter().take(count) {
            match task {
                LightQueueTask::PreEvent(event) => before.push(event.clone()),
                LightQueueTask::PreUpdate(events) => before.extend(events.iter().cloned()),
                LightQueueTask::PostInitialize { .. } | LightQueueTask::PostNotify { .. } => {}
            }
        }

        // The queue owns its tracker. A failure poisons the queue and prevents
        // access to the partial state, so the update needs no full map clone.
        self.tracker.apply_drain_in_place(&before)?;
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
        self.post_changes.clear();
        for _ in 0..count {
            match self.tasks.pop_front()? {
                LightQueueTask::PreEvent(_) | LightQueueTask::PreUpdate(_) => {}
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
                    complete(
                        completion,
                        LightQueueView {
                            tracker: &self.tracker,
                        },
                    )?;
                }
                LightQueueTask::PostNotify { completion } => complete(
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
