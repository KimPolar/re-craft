//! Nonblocking publication of an already validated private world stage.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

use anyhow::Result;

use super::{
    FreshWorldPublishCheckpoint, FreshWorldPublishError, FreshWorldStage, PublishedFreshWorld,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FreshWorldPublishPhase {
    Verifying,
    Publishing,
    Published,
    Cancelled,
    Failed,
}

/// A failed thread launch retains the unmodified stage for retry.
#[derive(Debug)]
pub struct FreshWorldPublishStartError {
    pub stage: FreshWorldStage,
    pub error: std::io::Error,
}

pub enum FreshWorldPublishOutcome {
    Published(PublishedFreshWorld),
    Cancelled(FreshWorldStage),
    Failed(FreshWorldPublishError),
}

struct State {
    phase: FreshWorldPublishPhase,
    cancel_requested: bool,
}

struct Control(Mutex<State>);

impl Control {
    fn new() -> Self {
        Self(Mutex::new(State {
            phase: FreshWorldPublishPhase::Verifying,
            cancel_requested: false,
        }))
    }

    fn phase(&self) -> FreshWorldPublishPhase {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .phase
    }

    fn cancel(&self) -> bool {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if state.phase != FreshWorldPublishPhase::Verifying {
            return false;
        }
        state.cancel_requested = true;
        true
    }

    fn checkpoint(&self, checkpoint: FreshWorldPublishCheckpoint) -> Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if state.cancel_requested {
            return Err(Cancelled.into());
        }
        if checkpoint == FreshWorldPublishCheckpoint::BeforeReservation {
            state.phase = FreshWorldPublishPhase::Publishing;
        }
        Ok(())
    }

    fn finish(&self, phase: FreshWorldPublishPhase) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .phase = phase;
    }
}

#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("world publication cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// Publish on a worker so stage hashing and file operations do not block the
/// event loop. Callers must independently establish world completeness before
/// starting this worker; a sealed stage alone does not establish gameplay or
/// save compatibility.
pub struct FreshWorldPublishWorker {
    control: Arc<Control>,
    result: Option<Receiver<FreshWorldPublishOutcome>>,
}

impl FreshWorldPublishWorker {
    pub fn start(
        stage: FreshWorldStage,
        saves: PathBuf,
        name: String,
        default_name: String,
    ) -> std::result::Result<Self, FreshWorldPublishStartError> {
        Self::start_with_spawner(stage, saves, name, default_name, |task| {
            thread::Builder::new()
                .name("fresh-world-publication".into())
                .spawn(task)
                .map(|_| ())
        })
    }

    pub(super) fn start_with_spawner(
        stage: FreshWorldStage,
        saves: PathBuf,
        name: String,
        default_name: String,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> std::result::Result<Self, FreshWorldPublishStartError> {
        let control = Arc::new(Control::new());
        let worker_control = Arc::clone(&control);
        let (payload_sender, payload_receiver) = mpsc::sync_channel::<FreshWorldStage>(1);
        let (sender, result) = mpsc::channel();
        let task = Box::new(move || {
            let Ok(stage) = payload_receiver.recv() else {
                return;
            };
            let result = stage.publish_recoverable_with_checkpoint(
                &saves,
                &name,
                &default_name,
                |checkpoint| worker_control.checkpoint(checkpoint),
            );
            let (phase, outcome) = match result {
                Ok(world) => (
                    FreshWorldPublishPhase::Published,
                    FreshWorldPublishOutcome::Published(world),
                ),
                Err(FreshWorldPublishError::Retryable { error, stage })
                    if error.is::<Cancelled>() =>
                {
                    (
                        FreshWorldPublishPhase::Cancelled,
                        FreshWorldPublishOutcome::Cancelled(stage),
                    )
                }
                Err(error) => (
                    FreshWorldPublishPhase::Failed,
                    FreshWorldPublishOutcome::Failed(error),
                ),
            };
            worker_control.finish(phase);
            // If the receiver was dropped, cleanup runs on this worker.
            let _ = sender.send(outcome);
        });
        if let Err(error) = spawn(task) {
            return Err(FreshWorldPublishStartError { stage, error });
        }
        if let Err(error) = payload_sender.send(stage) {
            return Err(FreshWorldPublishStartError {
                stage: error.0,
                error: std::io::Error::other("publication worker stopped before accepting stage"),
            });
        }
        Ok(Self {
            control,
            result: Some(result),
        })
    }

    pub fn phase(&self) -> FreshWorldPublishPhase {
        self.control.phase()
    }

    /// Returns true only if cancellation was accepted before reservation.
    /// Keep polling after true to recover the stage for retry. After false,
    /// publication may still succeed or require recovery, so keep polling.
    pub fn cancel(&self) -> bool {
        self.control.cancel()
    }

    /// Poll once without waiting; a terminal outcome is returned at most once.
    /// A returned stage can be large. If it will not be retried, discard it on
    /// a worker rather than deleting its temporary tree on the event loop.
    pub fn try_result(&mut self) -> Result<Option<FreshWorldPublishOutcome>> {
        let Some(receiver) = &self.result else {
            return Ok(None);
        };
        match receiver.try_recv() {
            Ok(result) => {
                self.result = None;
                Ok(Some(result))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.result = None;
                self.control.finish(FreshWorldPublishPhase::Failed);
                anyhow::bail!("world publication worker stopped before returning a result")
            }
        }
    }
}

impl Drop for FreshWorldPublishWorker {
    fn drop(&mut self) {
        self.cancel();
        if let Some(receiver) = self.result.take() {
            discard_receiver(receiver);
        }
    }
}

fn discard_async<T: Send + 'static>(value: T) {
    let _ = thread::Builder::new()
        .name("fresh-world-publication-discard".into())
        .spawn(move || drop(value));
}

fn discard_receiver<T: Send + 'static>(receiver: Receiver<T>) {
    match receiver.try_recv() {
        Ok(value) => discard_async(value),
        // A result can arrive between the empty check and receiver destruction.
        // Move the receiver off-thread as well, so its queued value cannot be
        // dropped on the caller's event loop in that race.
        Err(TryRecvError::Empty) => discard_async(receiver),
        Err(TryRecvError::Disconnected) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_and_reservation_have_one_ordered_boundary() {
        let cancelled = Control::new();
        assert!(cancelled.cancel());
        assert!(
            cancelled
                .checkpoint(FreshWorldPublishCheckpoint::Verifying)
                .is_err()
        );
        assert!(
            cancelled
                .checkpoint(FreshWorldPublishCheckpoint::BeforeReservation)
                .is_err()
        );

        let publishing = Control::new();
        publishing
            .checkpoint(FreshWorldPublishCheckpoint::Verifying)
            .unwrap();
        publishing
            .checkpoint(FreshWorldPublishCheckpoint::BeforeReservation)
            .unwrap();
        assert_eq!(publishing.phase(), FreshWorldPublishPhase::Publishing);
        assert!(!publishing.cancel());
    }

    #[test]
    fn concurrent_cancel_and_reservation_cannot_both_succeed() {
        for _ in 0..128 {
            let control = Arc::new(Control::new());
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let other_control = Arc::clone(&control);
            let other_barrier = Arc::clone(&barrier);
            let cancel = thread::spawn(move || {
                other_barrier.wait();
                other_control.cancel()
            });
            barrier.wait();
            let reserved = control
                .checkpoint(FreshWorldPublishCheckpoint::BeforeReservation)
                .is_ok();
            let cancelled = cancel.join().unwrap();
            assert_ne!(reserved, cancelled);
        }
    }

    #[test]
    fn disconnected_worker_transitions_to_failed() {
        let (sender, receiver) = mpsc::channel();
        drop(sender);
        let mut worker = FreshWorldPublishWorker {
            control: Arc::new(Control::new()),
            result: Some(receiver),
        };
        assert!(worker.try_result().is_err());
        assert_eq!(worker.phase(), FreshWorldPublishPhase::Failed);
        assert!(!worker.cancel());
        assert!(worker.try_result().unwrap().is_none());
    }

    #[test]
    fn abandoned_results_are_discarded_without_blocking_the_caller() {
        use std::time::Duration;

        struct SlowDrop {
            entered: mpsc::SyncSender<()>,
            resume: mpsc::Receiver<()>,
        }
        impl Drop for SlowDrop {
            fn drop(&mut self) {
                self.entered.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        }

        for queued in [true, false] {
            let (entered, entered_rx) = mpsc::sync_channel(1);
            let (resume, resume_rx) = mpsc::sync_channel(1);
            let (sender, receiver) = mpsc::channel();
            let value = SlowDrop {
                entered,
                resume: resume_rx,
            };
            if queued {
                sender.send(value).ok().unwrap();
                discard_receiver(receiver);
                entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                resume.send(()).unwrap();
            } else {
                discard_receiver(receiver);
                let producer = thread::spawn(move || {
                    let _ = sender.send(value);
                });
                entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                resume.send(()).unwrap();
                producer.join().unwrap();
            }
        }
    }
}
