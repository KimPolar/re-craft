//! Background disk capture for a frozen, partial session save.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

use anyhow::{Context, Result, ensure};
use native_persistence::{
    save::{WorldReadStamp, WorldSavePlan, WorldSessionGuard},
    world::{ChunkPos, DimensionId, SessionSaveSources, WorldReader},
};

use crate::loaded::{FrozenPartialSave, LoadedSession, PartialSaveLighting};

/// A failed lighting-worker start returns the unmodified frozen session.
pub struct SaveLightingStartError {
    frozen: Box<FrozenPartialSave>,
    error: anyhow::Error,
}

impl SaveLightingStartError {
    pub fn into_parts(self) -> (FrozenPartialSave, anyhow::Error) {
        (*self.frozen, self.error)
    }
}

impl std::fmt::Debug for SaveLightingStartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SaveLightingStartError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// One lighting pass owns the frozen session on a worker. Cancellation is
/// observed before or after the pass; the caller must keep polling to recover
/// the session, because a pass already in progress cannot be interrupted.
#[must_use]
pub struct PartialSaveLightingWorker {
    frozen: Arc<Mutex<Option<FrozenPartialSave>>>,
    result: Receiver<Option<PartialSaveLighting>>,
    cancelled: Arc<AtomicBool>,
}

#[must_use]
pub enum PartialSaveLightingPoll {
    Pending(PartialSaveLightingWorker),
    Ready {
        frozen: FrozenPartialSave,
        /// `None` means cancellation; an error means the worker stopped.
        result: Result<Option<PartialSaveLighting>>,
    },
}

impl PartialSaveLightingWorker {
    pub fn start(frozen: FrozenPartialSave) -> std::result::Result<Self, SaveLightingStartError> {
        Self::start_inner(frozen, FrozenPartialSave::poll_lighting)
    }

    fn start_inner(
        frozen: FrozenPartialSave,
        work: impl FnOnce(&mut FrozenPartialSave) -> PartialSaveLighting + Send + 'static,
    ) -> std::result::Result<Self, SaveLightingStartError> {
        let frozen = Arc::new(Mutex::new(Some(frozen)));
        let worker_frozen = Arc::clone(&frozen);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (send, result) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("minecraft-save-lighting".into())
            .spawn(move || {
                let mut locked = worker_frozen
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let progress = if worker_cancelled.load(Ordering::Acquire) {
                    None
                } else {
                    Some(work(locked.as_mut().expect("worker owns frozen session")))
                };
                drop(locked);
                let _ = send.send(progress);
            });
        if let Err(error) = thread {
            let frozen = frozen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("failed worker retained frozen session");
            return Err(SaveLightingStartError {
                frozen: Box::new(frozen),
                error: error.into(),
            });
        }
        Ok(Self {
            frozen,
            result,
            cancelled,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Poll without waiting for lighting. On failure, the frozen session is
    /// returned but its partial lighting work must not be used to save.
    pub fn poll(self) -> PartialSaveLightingPoll {
        let result = match self.result.try_recv() {
            Ok(_) if self.cancelled.load(Ordering::Acquire) => Some(Ok(None)),
            Ok(progress) => Some(Ok(progress)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                "save lighting worker stopped unexpectedly"
            ))),
        };
        let Some(result) = result else {
            return PartialSaveLightingPoll::Pending(self);
        };
        let mut frozen = self
            .frozen
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .expect("completed lighting worker retained frozen session");
        if result.is_err() {
            frozen.mark_lighting_failed();
        }
        PartialSaveLightingPoll::Ready { frozen, result }
    }

    #[cfg(test)]
    pub(crate) fn start_with_test_work(
        frozen: FrozenPartialSave,
        work: impl FnOnce(&mut FrozenPartialSave) -> PartialSaveLighting + Send + 'static,
    ) -> std::result::Result<Self, SaveLightingStartError> {
        Self::start_inner(frozen, work)
    }
}

impl Drop for PartialSaveLightingWorker {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Starting a worker can fail without consuming the frozen session.
pub struct SaveCaptureStartError {
    frozen: Box<FrozenPartialSave>,
    error: anyhow::Error,
}

impl SaveCaptureStartError {
    pub fn into_parts(self) -> (FrozenPartialSave, anyhow::Error) {
        (*self.frozen, self.error)
    }
}

impl std::fmt::Debug for SaveCaptureStartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SaveCaptureStartError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// The session stays on the caller's thread while the worker reads disk. The
/// result is still partial and does not authorize writing a playable world.
#[must_use]
pub struct PartialSaveCaptureWorker {
    frozen: Option<FrozenPartialSave>,
    result: Receiver<Result<SessionSaveSources>>,
    cancelled: Arc<AtomicBool>,
}

/// Completion always returns the frozen session, including on read failure or
/// worker panic. A pending worker remains owned by the caller.
#[must_use]
pub enum PartialSaveCapturePoll {
    Pending(PartialSaveCaptureWorker),
    Ready {
        frozen: FrozenPartialSave,
        result: Result<SessionSaveSources>,
    },
}

impl PartialSaveCaptureWorker {
    pub fn start(
        frozen: FrozenPartialSave,
        mut reader: WorldReader,
    ) -> std::result::Result<Self, SaveCaptureStartError> {
        let stamp = reader
            .session_guard()
            .context("save capture requires a locked world reader")
            .and_then(|guard| Self::validate_inputs(&frozen, &guard, reader.dimension()));
        let stamp = match stamp {
            Ok(stamp) => stamp,
            Err(error) => {
                return Err(SaveCaptureStartError {
                    frozen: Box::new(frozen),
                    error,
                });
            }
        };
        let positions = frozen.source_positions().clone();
        let dimension = reader.dimension().clone();
        Self::spawn(frozen, move || {
            Self::capture_at_stamp(&mut reader, positions, &stamp, &dimension)
        })
    }

    /// Open the locked world and capture its save inputs on the worker. The
    /// event-loop caller keeps the frozen session and can cancel without I/O.
    pub fn start_opening(
        frozen: FrozenPartialSave,
        world_dir: std::path::PathBuf,
        dimension: DimensionId,
        guard: WorldSessionGuard,
    ) -> std::result::Result<Self, SaveCaptureStartError> {
        let open_dimension = dimension.clone();
        let open_guard = guard.clone();
        Self::start_checked_opening(frozen, &guard, &dimension, move || {
            WorldReader::open_with_session(&world_dir, open_dimension, open_guard)
        })
    }

    fn validate_inputs(
        frozen: &FrozenPartialSave,
        guard: &WorldSessionGuard,
        dimension: &DimensionId,
    ) -> Result<WorldReadStamp> {
        let stamp = guard.read_stamp()?;
        ensure!(
            frozen.belongs_to_world(&stamp),
            "save reader belongs to another world session"
        );
        ensure!(
            dimension == &DimensionId::parse(frozen.dimension())?,
            "save reader belongs to another dimension"
        );
        Ok(stamp)
    }

    fn start_checked_opening(
        frozen: FrozenPartialSave,
        guard: &WorldSessionGuard,
        dimension: &DimensionId,
        open: impl FnOnce() -> Result<WorldReader> + Send + 'static,
    ) -> std::result::Result<Self, SaveCaptureStartError> {
        let stamp = match Self::validate_inputs(&frozen, guard, dimension) {
            Ok(stamp) => stamp,
            Err(error) => {
                return Err(SaveCaptureStartError {
                    frozen: Box::new(frozen),
                    error,
                });
            }
        };
        let positions = frozen.source_positions().clone();
        let dimension = dimension.clone();
        Self::spawn(frozen, move || {
            ensure!(stamp.is_current(), "save world changed before opening");
            let mut reader = open()?;
            Self::capture_at_stamp(&mut reader, positions, &stamp, &dimension)
        })
    }

    fn capture_at_stamp(
        reader: &mut WorldReader,
        positions: std::collections::BTreeSet<ChunkPos>,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
    ) -> Result<SessionSaveSources> {
        let guard = reader
            .session_guard()
            .context("save capture requires a locked world reader")?;
        ensure!(
            stamp.belongs_to_session(&guard) && reader.dimension() == dimension,
            "opened save reader belongs to another world or dimension"
        );
        ensure!(stamp.is_current(), "save world changed before capture");
        let sources = reader.capture_session_save_sources(positions)?;
        ensure!(
            stamp.is_current() && sources.stamp().epoch() == stamp.epoch(),
            "save world changed during capture"
        );
        Ok(sources)
    }

    fn spawn(
        frozen: FrozenPartialSave,
        work: impl FnOnce() -> Result<SessionSaveSources> + Send + 'static,
    ) -> std::result::Result<Self, SaveCaptureStartError> {
        let (send, result) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let thread = std::thread::Builder::new()
            .name("minecraft-save-capture".into())
            .spawn(move || {
                if worker_cancelled.load(Ordering::Acquire) {
                    return;
                }
                let capture = work();
                if !worker_cancelled.load(Ordering::Acquire) {
                    let _ = send.send(capture);
                }
            });
        if let Err(error) = thread {
            return Err(SaveCaptureStartError {
                frozen: Box::new(frozen),
                error: error.into(),
            });
        }
        Ok(Self {
            frozen: Some(frozen),
            result,
            cancelled,
        })
    }

    /// Poll without blocking the window thread. The ready result always
    /// carries the frozen session alongside either the capture or its error.
    pub fn poll(self) -> PartialSaveCapturePoll {
        let result = match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                "save capture worker stopped unexpectedly"
            ))),
        };
        match result {
            None => PartialSaveCapturePoll::Pending(self),
            Some(result) => PartialSaveCapturePoll::Ready {
                frozen: self.into_frozen(),
                result,
            },
        }
    }

    /// Recover the session after success, failure, or cancellation. A read
    /// already in progress may finish in the background; it cannot write.
    pub fn into_frozen(mut self) -> FrozenPartialSave {
        self.cancelled.store(true, Ordering::Release);
        self.frozen
            .take()
            .expect("worker retains its frozen session")
    }

    #[cfg(test)]
    pub(crate) fn start_with_test_work(
        frozen: FrozenPartialSave,
        work: impl FnOnce() -> Result<SessionSaveSources> + Send + 'static,
    ) -> std::result::Result<Self, SaveCaptureStartError> {
        Self::spawn(frozen, work)
    }

    #[cfg(test)]
    pub(crate) fn start_with_test_open(
        frozen: FrozenPartialSave,
        guard: &WorldSessionGuard,
        dimension: &DimensionId,
        open: impl FnOnce() -> Result<WorldReader> + Send + 'static,
    ) -> std::result::Result<Self, SaveCaptureStartError> {
        Self::start_checked_opening(frozen, guard, dimension, open)
    }
}

impl Drop for PartialSaveCaptureWorker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

/// A failed planning-worker start returns the frozen session for retry.
pub struct SavePlanningStartError {
    frozen: Box<FrozenPartialSave>,
    error: anyhow::Error,
}

impl SavePlanningStartError {
    pub fn into_parts(self) -> (FrozenPartialSave, anyhow::Error) {
        (*self.frozen, self.error)
    }
}

impl std::fmt::Debug for SavePlanningStartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SavePlanningStartError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// Build a partial save plan without blocking the window thread. The worker
/// borrows the frozen session for the entire calculation; cancellation waits
/// for that borrow to end before returning the session. Neither a plan nor a
/// completed worker authorizes writing a playable world.
#[must_use]
pub struct PartialSavePlanningWorker {
    frozen: Arc<Mutex<Option<FrozenPartialSave>>>,
    result: Receiver<Result<Option<WorldSavePlan>>>,
    cancelled: Arc<AtomicBool>,
    stamp: WorldReadStamp,
}

#[must_use]
pub enum PartialSavePlanningPoll {
    Pending(PartialSavePlanningWorker),
    Ready {
        frozen: FrozenPartialSave,
        /// `None` means cancellation. A failed or stale plan is never returned.
        result: Result<Option<WorldSavePlan>>,
    },
}

impl PartialSavePlanningWorker {
    /// `build` must only prepare a plan from the supplied frozen session and
    /// captured sources; it must not write the world. Complete gameplay-save
    /// coverage and the final transactional write remain caller obligations.
    pub fn start(
        frozen: FrozenPartialSave,
        sources: SessionSaveSources,
        build: impl FnOnce(&LoadedSession, &SessionSaveSources) -> Result<WorldSavePlan>
        + Send
        + 'static,
    ) -> std::result::Result<Self, SavePlanningStartError> {
        let stamp = sources.stamp().clone();
        let valid = (|| -> Result<()> {
            ensure!(
                frozen.belongs_to_world(&stamp),
                "save sources belong to another world session"
            );
            ensure!(
                sources.chunks().dimension() == &DimensionId::parse(frozen.dimension())?,
                "save sources belong to another dimension"
            );
            ensure!(stamp.is_current(), "save sources became stale");
            Ok(())
        })();
        if let Err(error) = valid {
            return Err(SavePlanningStartError {
                frozen: Box::new(frozen),
                error,
            });
        }

        let frozen = Arc::new(Mutex::new(Some(frozen)));
        let worker_frozen = Arc::clone(&frozen);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_stamp = stamp.clone();
        let (send, result) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("minecraft-save-planning".into())
            .spawn(move || {
                let locked = worker_frozen
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let planned = if worker_cancelled.load(Ordering::Acquire) {
                    Ok(None)
                } else {
                    (|| {
                        ensure!(worker_stamp.is_current(), "save sources became stale");
                        let plan = build(
                            locked
                                .as_ref()
                                .expect("worker owns frozen session")
                                .session(),
                            &sources,
                        )?;
                        ensure!(worker_stamp.is_current(), "save sources became stale");
                        Ok(Some(plan))
                    })()
                };
                drop(locked);
                let _ = send.send(planned);
            });
        if let Err(error) = thread {
            let frozen = frozen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("failed worker retained frozen session");
            return Err(SavePlanningStartError {
                frozen: Box::new(frozen),
                error: error.into(),
            });
        }
        Ok(Self {
            frozen,
            result,
            cancelled,
            stamp,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Poll without waiting for planning. Continue polling after cancellation
    /// so the frozen session can be resumed when the calculation finishes.
    pub fn poll(self) -> PartialSavePlanningPoll {
        let result = match self.result.try_recv() {
            Ok(_) if self.cancelled.load(Ordering::Acquire) => Some(Ok(None)),
            Ok(Ok(Some(_))) if !self.stamp.is_current() => {
                Some(Err(anyhow::anyhow!("save sources became stale")))
            }
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                "save planning worker stopped unexpectedly"
            ))),
        };
        let Some(result) = result else {
            return PartialSavePlanningPoll::Pending(self);
        };
        let frozen = self
            .frozen
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .expect("completed planning worker retained frozen session");
        PartialSavePlanningPoll::Ready { frozen, result }
    }
}

impl Drop for PartialSavePlanningWorker {
    fn drop(&mut self) {
        self.cancel();
    }
}
