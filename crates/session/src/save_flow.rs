//! Nonblocking orchestration of a frozen partial session save.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use native_persistence::{
    edit::BlockChange,
    save::{WorldReadStamp, WorldSavePlan, WorldSaveResult, WorldSessionGuard},
    world::{DimensionId, SessionSaveSources},
};
use native_world::loaded::ChunkPos;

use crate::{
    loaded::{FrozenPartialSave, LoadedSession, PartialSaveLighting, PendingBlockLightRegion},
    save_capture::{
        PartialSaveCapturePoll, PartialSaveCaptureWorker, PartialSaveLightingPoll,
        PartialSaveLightingWorker, PartialSavePlanningPoll, PartialSavePlanningWorker,
        PartialSaveWritePoll, PartialSaveWriteWorker,
    },
};

type PlanBuilder =
    Box<dyn FnOnce(&LoadedSession, &SessionSaveSources) -> Result<WorldSavePlan> + Send>;
type ChangeValidator = Box<dyn FnMut(&DimensionId, &BlockChange) -> Result<()> + Send>;
const LIGHTING_RETRY_DELAY: Duration = Duration::from_millis(10);

/// A failed start always returns the untouched frozen session.
pub struct SaveFlowStartError {
    frozen: Box<FrozenPartialSave>,
    error: anyhow::Error,
}

impl SaveFlowStartError {
    pub fn into_parts(self) -> (FrozenPartialSave, anyhow::Error) {
        (*self.frozen, self.error)
    }
}

impl std::fmt::Debug for SaveFlowStartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SaveFlowStartError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveFlowPhase {
    Lighting,
    Capturing,
    Planning,
    Writing,
}

enum State {
    Lighting(PartialSaveLightingWorker),
    WaitingLighting {
        frozen: Box<FrozenPartialSave>,
        retry_at: Instant,
    },
    Capturing(PartialSaveCaptureWorker),
    Planning(PartialSavePlanningWorker),
    Writing(PartialSaveWriteWorker),
}

/// Coordinates background lighting, capture, planning and transactional write.
/// This only handles a partial save; callers must prove complete gameplay
/// coverage before authorizing writes to a real world. Keep polling through a
/// completed or failed write before closing the world or exiting the process.
#[must_use]
pub struct PartialSaveFlow {
    state: Option<State>,
    world_dir: PathBuf,
    dimension: DimensionId,
    guard: WorldSessionGuard,
    stamp: WorldReadStamp,
    build: Option<PlanBuilder>,
    validate: Option<ChangeValidator>,
    cancelled: bool,
    lighting: Option<PartialSaveLighting>,
}

pub enum SaveFlowOutcome {
    Saved(WorldSaveResult),
    Cancelled,
    /// The frozen session cannot finish lighting with its current inputs.
    UnsettledLighting {
        lighting: PartialSaveLighting,
        missing_sky_chunks: BTreeSet<ChunkPos>,
        pending_block_regions: Vec<PendingBlockLightRegion>,
    },
}

#[must_use]
pub enum SaveFlowPoll {
    Pending(PartialSaveFlow),
    Ready {
        frozen: FrozenPartialSave,
        /// A write error can leave an interrupted transaction to recover.
        result: Result<SaveFlowOutcome>,
    },
}

impl PartialSaveFlow {
    pub fn start(
        frozen: FrozenPartialSave,
        world_dir: PathBuf,
        dimension: DimensionId,
        guard: WorldSessionGuard,
        build: impl FnOnce(&LoadedSession, &SessionSaveSources) -> Result<WorldSavePlan>
        + Send
        + 'static,
        validate: impl FnMut(&DimensionId, &BlockChange) -> Result<()> + Send + 'static,
    ) -> std::result::Result<Self, SaveFlowStartError> {
        let valid = (|| -> Result<WorldReadStamp> {
            let stamp = guard.read_stamp()?;
            ensure!(
                frozen.belongs_to_world(&stamp),
                "save flow belongs to another world session"
            );
            ensure!(
                dimension == DimensionId::parse(frozen.dimension())?,
                "save flow belongs to another dimension"
            );
            Ok(stamp)
        })();
        let stamp = match valid {
            Ok(stamp) => stamp,
            Err(error) => {
                return Err(SaveFlowStartError {
                    frozen: Box::new(frozen),
                    error,
                });
            }
        };
        let worker = PartialSaveLightingWorker::start(frozen).map_err(|error| {
            let (frozen, error) = error.into_parts();
            SaveFlowStartError {
                frozen: Box::new(frozen),
                error,
            }
        })?;
        Ok(Self {
            state: Some(State::Lighting(worker)),
            world_dir,
            dimension,
            guard,
            stamp,
            build: Some(Box::new(build)),
            validate: Some(Box::new(validate)),
            cancelled: false,
            lighting: None,
        })
    }

    pub fn phase(&self) -> SaveFlowPhase {
        match self.state.as_ref().expect("active save flow has a phase") {
            State::Lighting(_) | State::WaitingLighting { .. } => SaveFlowPhase::Lighting,
            State::Capturing(_) => SaveFlowPhase::Capturing,
            State::Planning(_) => SaveFlowPhase::Planning,
            State::Writing(_) => SaveFlowPhase::Writing,
        }
    }

    pub fn lighting_progress(&self) -> Option<PartialSaveLighting> {
        self.lighting
    }

    /// The earliest useful poll while waiting for an in-flight sky-light job.
    pub fn next_poll_deadline(&self) -> Option<Instant> {
        match self.state.as_ref().expect("active save flow has a phase") {
            State::WaitingLighting { retry_at, .. } => Some(*retry_at),
            _ => None,
        }
    }

    /// Returns false after writing has started. The actual write result must
    /// still be polled; a late cancellation never masks success or failure.
    pub fn cancel(&mut self) -> bool {
        if self.cancelled {
            return true;
        }
        let accepted = match self.state.as_ref().expect("active save flow has a phase") {
            State::Lighting(worker) => {
                worker.cancel();
                true
            }
            State::WaitingLighting { .. } => true,
            State::Capturing(_) => true,
            State::Planning(worker) => {
                worker.cancel();
                true
            }
            State::Writing(worker) => worker.cancel(),
        };
        self.cancelled = accepted;
        accepted
    }

    /// Polls one transition without performing disk or lighting work on the
    /// calling thread. A successfully written session must not resume until
    /// its saved sources have been rebased.
    pub fn poll(mut self) -> SaveFlowPoll {
        match self.state.take().expect("active save flow has a phase") {
            State::Lighting(worker) => match worker.poll() {
                PartialSaveLightingPoll::Pending(worker) => {
                    self.state = Some(State::Lighting(worker));
                }
                PartialSaveLightingPoll::Ready { frozen, result } => match result {
                    Err(error) => return Self::ready(frozen, Err(error)),
                    Ok(None) => return Self::ready(frozen, Ok(SaveFlowOutcome::Cancelled)),
                    Ok(Some(progress)) => {
                        self.lighting = Some(progress);
                        if !self.stamp.is_current() {
                            return Self::ready(
                                frozen,
                                Err(anyhow::anyhow!("world changed while preparing save")),
                            );
                        }
                        if progress.is_settled() {
                            match PartialSaveCaptureWorker::start_opening(
                                frozen,
                                self.world_dir.clone(),
                                self.dimension.clone(),
                                self.guard.clone(),
                            ) {
                                Ok(worker) => self.state = Some(State::Capturing(worker)),
                                Err(error) => {
                                    let (frozen, error) = error.into_parts();
                                    return Self::ready(frozen, Err(error));
                                }
                            }
                        } else if frozen.lighting_needs_world_data(progress) {
                            let missing_sky_chunks = frozen.session().missing_sky_chunks().clone();
                            let pending_block_regions = frozen.pending_block_light_regions();
                            return Self::ready(
                                frozen,
                                Ok(SaveFlowOutcome::UnsettledLighting {
                                    lighting: progress,
                                    missing_sky_chunks,
                                    pending_block_regions,
                                }),
                            );
                        } else if frozen.lighting_waits_for_worker() {
                            self.state = Some(State::WaitingLighting {
                                frozen: Box::new(frozen),
                                retry_at: Instant::now() + LIGHTING_RETRY_DELAY,
                            });
                        } else {
                            match PartialSaveLightingWorker::start(frozen) {
                                Ok(worker) => self.state = Some(State::Lighting(worker)),
                                Err(error) => {
                                    let (frozen, error) = error.into_parts();
                                    return Self::ready(frozen, Err(error));
                                }
                            }
                        }
                    }
                },
            },
            State::WaitingLighting { frozen, retry_at } => {
                if self.cancelled {
                    return Self::ready(*frozen, Ok(SaveFlowOutcome::Cancelled));
                }
                if !self.stamp.is_current() {
                    return Self::ready(
                        *frozen,
                        Err(anyhow::anyhow!("world changed while preparing save")),
                    );
                }
                if Instant::now() < retry_at {
                    self.state = Some(State::WaitingLighting { frozen, retry_at });
                } else {
                    match PartialSaveLightingWorker::start(*frozen) {
                        Ok(worker) => self.state = Some(State::Lighting(worker)),
                        Err(error) => {
                            let (frozen, error) = error.into_parts();
                            return Self::ready(frozen, Err(error));
                        }
                    }
                }
            }
            State::Capturing(worker) => {
                if self.cancelled {
                    return Self::ready(worker.into_frozen(), Ok(SaveFlowOutcome::Cancelled));
                }
                match worker.poll() {
                    PartialSaveCapturePoll::Pending(worker) => {
                        self.state = Some(State::Capturing(worker));
                    }
                    PartialSaveCapturePoll::Ready { frozen, result } => match result {
                        Err(error) => return Self::ready(frozen, Err(error)),
                        Ok(sources) => {
                            if !self.stamp.is_current()
                                || sources.stamp().epoch() != self.stamp.epoch()
                            {
                                return Self::ready(
                                    frozen,
                                    Err(anyhow::anyhow!("world changed while preparing save")),
                                );
                            }
                            match PartialSavePlanningWorker::start(
                                frozen,
                                sources,
                                self.build.take().expect("save plan builder is present"),
                            ) {
                                Ok(worker) => self.state = Some(State::Planning(worker)),
                                Err(error) => {
                                    let (frozen, error) = error.into_parts();
                                    return Self::ready(frozen, Err(error));
                                }
                            }
                        }
                    },
                }
            }
            State::Planning(worker) => match worker.poll() {
                PartialSavePlanningPoll::Pending(worker) => {
                    self.state = Some(State::Planning(worker));
                }
                PartialSavePlanningPoll::Ready { frozen, result } => match result {
                    Err(error) => return Self::ready(frozen, Err(error)),
                    Ok(None) => return Self::ready(frozen, Ok(SaveFlowOutcome::Cancelled)),
                    Ok(Some(plan)) => match PartialSaveWriteWorker::start(
                        frozen,
                        plan,
                        self.validate.take().expect("save validator is present"),
                    ) {
                        Ok(worker) => self.state = Some(State::Writing(worker)),
                        Err(error) => {
                            let (frozen, error) = error.into_parts();
                            return Self::ready(frozen, Err(error));
                        }
                    },
                },
            },
            State::Writing(worker) => match worker.poll() {
                PartialSaveWritePoll::Pending(worker) => {
                    self.state = Some(State::Writing(worker));
                }
                PartialSaveWritePoll::Ready { frozen, result } => {
                    return Self::ready(
                        frozen,
                        result.map(|result| match result {
                            Some(saved) => SaveFlowOutcome::Saved(saved),
                            None => SaveFlowOutcome::Cancelled,
                        }),
                    );
                }
            },
        }
        SaveFlowPoll::Pending(self)
    }

    fn ready(frozen: FrozenPartialSave, result: Result<SaveFlowOutcome>) -> SaveFlowPoll {
        SaveFlowPoll::Ready { frozen, result }
    }

    #[cfg(test)]
    pub(crate) fn test_writing(worker: PartialSaveWriteWorker, guard: WorldSessionGuard) -> Self {
        let stamp = guard.read_stamp().unwrap();
        Self {
            state: Some(State::Writing(worker)),
            world_dir: PathBuf::new(),
            dimension: DimensionId::parse("overworld").unwrap(),
            guard,
            stamp,
            build: None,
            validate: None,
            cancelled: false,
            lighting: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_capturing(
        worker: PartialSaveCaptureWorker,
        guard: WorldSessionGuard,
    ) -> Self {
        let stamp = guard.read_stamp().unwrap();
        Self {
            state: Some(State::Capturing(worker)),
            world_dir: PathBuf::new(),
            dimension: DimensionId::parse("overworld").unwrap(),
            guard,
            stamp,
            build: None,
            validate: None,
            cancelled: false,
            lighting: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_lighting(
        worker: PartialSaveLightingWorker,
        guard: WorldSessionGuard,
    ) -> Self {
        let stamp = guard.read_stamp().unwrap();
        Self {
            state: Some(State::Lighting(worker)),
            world_dir: PathBuf::new(),
            dimension: DimensionId::parse("overworld").unwrap(),
            guard,
            stamp,
            build: Some(Box::new(|_, _| panic!("stale flow must not plan"))),
            validate: Some(Box::new(|_, _| panic!("stale flow must not write"))),
            cancelled: false,
            lighting: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_waiting(
        frozen: FrozenPartialSave,
        guard: WorldSessionGuard,
        retry_at: Instant,
    ) -> Self {
        let stamp = guard.read_stamp().unwrap();
        Self {
            state: Some(State::WaitingLighting {
                frozen: Box::new(frozen),
                retry_at,
            }),
            world_dir: PathBuf::new(),
            dimension: DimensionId::parse("overworld").unwrap(),
            guard,
            stamp,
            build: None,
            validate: None,
            cancelled: false,
            lighting: None,
        }
    }
}
