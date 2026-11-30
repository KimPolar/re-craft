//! Replay delivered terrain events away from the simulation thread.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

use anyhow::{Result, ensure};
use native_world::loaded::BlockState;

use super::{SessionLightReplay, SessionLightStep, TerrainEventBatch, TerrainObservation};

/// A start failure preserves the replay, events and steps for retry.
pub struct SessionLightReplayStartError {
    pub replay: SessionLightReplay,
    pub batch: TerrainEventBatch,
    pub steps: Vec<SessionLightStep>,
    pub error: anyhow::Error,
}

/// A failed or cancelled replay retains the previous revision and its events.
pub enum SessionLightReplayResult {
    Completed(SessionLightReplay),
    Failed {
        replay: SessionLightReplay,
        batch: TerrainEventBatch,
        steps: Vec<SessionLightStep>,
        error: anyhow::Error,
    },
}

struct Completion {
    before: SessionLightReplay,
    after: Option<SessionLightReplay>,
    batch: TerrainEventBatch,
    steps: Vec<SessionLightStep>,
    error: Option<anyhow::Error>,
}

/// Runs one contiguous event batch without blocking the session. The caller
/// supplies the actual light-engine operations and drain boundaries; terrain
/// events alone do not establish Java's asynchronous execution order.
///
/// Later session events can be collected while this worker runs. A successful
/// replay is still private and must be caught up and verified against the
/// session before it is used by a generation worker.
pub struct SessionLightReplayWorker {
    cancelled: Arc<AtomicBool>,
    result: Receiver<Completion>,
    finished: bool,
}

impl SessionLightReplayWorker {
    pub fn start(
        observation: &TerrainObservation,
        replay: SessionLightReplay,
        batch: TerrainEventBatch,
        steps: Vec<SessionLightStep>,
        is_air: impl FnMut(&BlockState) -> Option<bool> + Send + 'static,
    ) -> std::result::Result<Self, SessionLightReplayStartError> {
        let cursor = observation.replay_cursor();
        if let Err(error) = replay.validate_batch_at(&cursor, &batch) {
            return Err(SessionLightReplayStartError {
                replay,
                batch,
                steps,
                error,
            });
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        // Do not transfer ownership until the operating system has created the
        // worker. This also returns the request if the worker exits early.
        let (request_sender, request_receiver) = mpsc::sync_channel(1);
        let spawn = thread::Builder::new()
            .name("terrain-light-replay".into())
            .spawn(move || {
                let Ok((before, batch, steps, is_air)): std::result::Result<
                    (
                        SessionLightReplay,
                        TerrainEventBatch,
                        Vec<SessionLightStep>,
                        _,
                    ),
                    _,
                > = request_receiver.recv() else {
                    return;
                };
                let mut candidate = before.clone();
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    candidate.apply_batch_at(&cursor, &batch, &steps, is_air, || {
                        ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "terrain light replay was cancelled"
                        );
                        Ok(())
                    })
                }));
                let (after, error) = match outcome {
                    Ok(Ok(())) => (Some(candidate), None),
                    Ok(Err(error)) => (None, Some(error)),
                    Err(_) => (None, Some(anyhow::anyhow!("terrain light replay panicked"))),
                };
                let _ = sender.send(Completion {
                    before,
                    after,
                    batch,
                    steps,
                    error,
                });
            });
        if let Err(error) = spawn {
            return Err(SessionLightReplayStartError {
                replay,
                batch,
                steps,
                error: anyhow::Error::new(error).context("cannot start terrain light replay"),
            });
        }
        if let Err(error) = request_sender.send((replay, batch, steps, is_air)) {
            let (replay, batch, steps, _) = error.0;
            return Err(SessionLightReplayStartError {
                replay,
                batch,
                steps,
                error: anyhow::anyhow!("terrain light worker stopped before accepting work"),
            });
        }
        Ok(Self {
            cancelled,
            result,
            finished: false,
        })
    }

    /// Cancellation is checked between replay operations and before returning
    /// a result. A single light-engine operation may take longer to finish.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(&mut self) -> Result<Option<SessionLightReplayResult>> {
        ensure!(!self.finished, "terrain light worker has already finished");
        let completion = match self.result.try_recv() {
            Ok(completion) => completion,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("terrain light worker stopped without a result");
            }
        };
        self.finished = true;
        let Completion {
            before,
            after,
            batch,
            steps,
            error,
        } = completion;
        if self.cancelled.load(Ordering::Acquire) {
            discard_async(after);
            return Ok(Some(SessionLightReplayResult::Failed {
                replay: before,
                batch,
                steps,
                error: anyhow::anyhow!("terrain light replay was cancelled"),
            }));
        }
        if let Some(error) = error {
            return Ok(Some(SessionLightReplayResult::Failed {
                replay: before,
                batch,
                steps,
                error,
            }));
        }
        let replay = after.expect("successful terrain light replay has a result");
        discard_async((before, batch, steps));
        Ok(Some(SessionLightReplayResult::Completed(replay)))
    }
}

impl Drop for SessionLightReplayWorker {
    fn drop(&mut self) {
        self.cancel();
        match self.result.try_recv() {
            Ok(completion) => discard_async(completion),
            Err(TryRecvError::Empty) => {
                let (_, replacement) = mpsc::channel();
                discard_async(std::mem::replace(&mut self.result, replacement));
            }
            Err(TryRecvError::Disconnected) => {}
        }
    }
}

// Releasing a replay or event batch can free many chunk arrays. Keep that
// work off the session thread, including when a worker is abandoned.
fn discard_async<T: Send + 'static>(value: T) {
    let _ = thread::Builder::new()
        .name("terrain-light-discard".into())
        .spawn(move || drop(value));
}
