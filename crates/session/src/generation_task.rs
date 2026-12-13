//! Drive one chunk generation task through Java's loading/generation layers.
//!
//! A worker still has to perform and validate each actual disk or generation
//! operation. A scheduled layer is not a completed chunk, and this coordinator
//! does not authorize saving or attach data to a playable world.

use std::sync::{Arc, Weak};

use anyhow::{Context, Result, ensure};
use native_world::loaded::ChunkPos;

use crate::{
    accessible_chunk::GenerationFutureResult,
    loading_holders::{
        GenerationStep, GenerationStepState, GenerationStepWatch, LoadingHolders,
        StageGenerationRequest, StartedGenerationStage,
    },
    worldgen::schedule::GenerationStage,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GenerationStepMode {
    Loading,
    Generation,
}

/// A worker either retains the token until a later completion or returns an
/// already completed operation. The token must belong to the dispatched step.
pub enum GenerationDispatch {
    Pending,
    Complete(StartedGenerationStage, GenerationFutureResult),
}

/// Starting a worker failed before it accepted ownership of the token.
pub struct GenerationDispatchError {
    pub started: StartedGenerationStage,
    pub error: anyhow::Error,
}

/// Stable identity of one worker and its world-specific inputs. A replacement
/// worker must not resume a task created for the previous worker's state.
#[derive(Default)]
pub struct GenerationTaskWorkerIdentity(Arc<()>);

/// Actual generation and loading are supplied by the world owner. Persisted
/// status must describe the holder's completed EMPTY result in this world,
/// not an unvalidated file observation or a different session's chunk.
pub trait GenerationTaskWorker {
    fn identity(&self) -> &GenerationTaskWorkerIdentity;

    /// Check that this worker belongs to the coordinator and its live world.
    /// Real disk results still need a current read lease when attached.
    fn validate(&self, holders: &LoadingHolders) -> Result<()>;

    fn persisted_status(
        &mut self,
        holders: &LoadingHolders,
        position: ChunkPos,
    ) -> Result<Option<GenerationStage>>;

    fn start(
        &mut self,
        started: StartedGenerationStage,
        mode: GenerationStepMode,
    ) -> std::result::Result<GenerationDispatch, GenerationDispatchError>;
}

#[derive(Clone, Debug)]
pub enum GenerationTaskPoll {
    /// Resume this task before dispatching other simulation or generation
    /// work. Rendering and platform event handling may continue meanwhile.
    Yielded,
    /// Java waits for the last unfinished future in the scheduled layer.
    Waiting {
        position: ChunkPos,
        stage: GenerationStage,
        watch: GenerationStepWatch,
    },
    /// The next layer is above the caller's current stage limit.
    StageBoundary {
        next: GenerationStage,
    },
    Finished {
        cancelled: bool,
    },
}

struct PendingStep {
    position: ChunkPos,
    stage: GenerationStage,
    watch: GenerationStepWatch,
}

struct Layer {
    stage: GenerationStage,
    generation: bool,
    positions: Vec<ChunkPos>,
    next: usize,
}

impl Layer {
    fn new(
        center: ChunkPos,
        target: GenerationStage,
        stage: GenerationStage,
        generation: bool,
    ) -> Result<Self> {
        let positions = if generation {
            target.generation_layer_positions(stage, center)?.collect()
        } else {
            target.loading_layer_positions(stage, center)?.collect()
        };
        Ok(Self {
            stage,
            generation,
            positions,
            next: 0,
        })
    }
}

/// One dispatched task and its claimed neighborhood. Do not drop a running
/// task as a substitute for cancellation: already-started work must drain.
#[must_use]
pub struct GenerationTaskRunner {
    request: Option<StageGenerationRequest>,
    scheduled: Option<GenerationStage>,
    needs_generation: bool,
    layer: Option<Layer>,
    pending: Vec<PendingStep>,
    worker: Option<Weak<()>>,
    failed: bool,
}

impl GenerationTaskRunner {
    pub fn new(request: StageGenerationRequest) -> Self {
        Self {
            request: Some(request),
            scheduled: None,
            needs_generation: false,
            layer: None,
            pending: Vec::new(),
            worker: None,
            failed: false,
        }
    }

    pub fn cancel(&self) -> Result<()> {
        self.request
            .as_ref()
            .context("generation task is already finished")?
            .mark_for_cancellation();
        Ok(())
    }

    pub fn target(&self) -> Option<GenerationStage> {
        self.request.as_ref().map(StageGenerationRequest::target)
    }

    /// Advance by at most `budget` layer visits or completed future drains.
    /// A failed worker poisons this task; its session must stop or recover
    /// without publishing unverified chunk data.
    pub fn poll(
        &mut self,
        holders: &mut LoadingHolders,
        worker: &mut impl GenerationTaskWorker,
        budget: usize,
    ) -> Result<GenerationTaskPoll> {
        self.poll_with_limit(holders, worker, budget, None)
    }

    /// Advance through a supported stage and stop before dispatching any
    /// later layer. Resume with the same limit until the boundary is reached.
    pub fn poll_through(
        &mut self,
        holders: &mut LoadingHolders,
        worker: &mut impl GenerationTaskWorker,
        budget: usize,
        limit: GenerationStage,
    ) -> Result<GenerationTaskPoll> {
        self.poll_with_limit(holders, worker, budget, Some(limit))
    }

    fn poll_with_limit(
        &mut self,
        holders: &mut LoadingHolders,
        worker: &mut impl GenerationTaskWorker,
        budget: usize,
        limit: Option<GenerationStage>,
    ) -> Result<GenerationTaskPoll> {
        ensure!(!self.failed, "generation task has failed");
        let result = self.poll_inner(holders, worker, budget, limit);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn poll_inner(
        &mut self,
        holders: &mut LoadingHolders,
        worker: &mut impl GenerationTaskWorker,
        mut budget: usize,
        limit: Option<GenerationStage>,
    ) -> Result<GenerationTaskPoll> {
        let request = self
            .request
            .as_ref()
            .context("generation task is already finished")?;
        holders.validate_stage_generation_request(request)?;
        let worker_identity = Arc::downgrade(&worker.identity().0);
        if let Some(previous) = &self.worker {
            ensure!(
                Weak::ptr_eq(previous, &worker_identity),
                "generation task belongs to another worker"
            );
        } else {
            self.worker = Some(worker_identity);
        }
        worker.validate(holders)?;
        loop {
            if let Some(layer) = &mut self.layer {
                if request.is_cancelled() || layer.next == layer.positions.len() {
                    self.scheduled = Some(layer.stage);
                    self.layer = None;
                    continue;
                }
                if limit.is_some_and(|limit| layer.stage > limit) {
                    return Ok(GenerationTaskPoll::StageBoundary { next: layer.stage });
                }
                if budget == 0 {
                    return Ok(GenerationTaskPoll::Yielded);
                }
                let position = layer.positions[layer.next];
                let stage = layer.stage;
                let generation = layer.generation;
                layer.next += 1;
                budget -= 1;

                let persisted = worker.persisted_status(holders, position)?;
                let generates = persisted.is_some_and(|status| stage > status);
                ensure!(
                    !generates || generation,
                    "chunk needs generation during a loading-only layer"
                );
                let mode = if generates {
                    GenerationStepMode::Generation
                } else {
                    GenerationStepMode::Loading
                };
                let step = holders
                    .begin_claimed_generation_stage(request, position, stage)?
                    .context("claimed generation holder disappeared")?;
                let watch = match step {
                    GenerationStep::Started(started) => {
                        let watch = started.watch();
                        match worker.start(started, mode) {
                            Ok(GenerationDispatch::Pending) => {}
                            Ok(GenerationDispatch::Complete(started, result)) => {
                                ensure!(
                                    started.matches_watch(&watch),
                                    "worker returned another stage"
                                );
                                holders.finish_generation_stage(&started, result)?;
                            }
                            Err(failure) => {
                                ensure!(
                                    failure.started.matches_watch(&watch),
                                    "worker failed another stage"
                                );
                                holders.fail_generation_stage(&failure.started)?;
                                return Err(failure
                                    .error
                                    .context("generation worker failed to start"));
                            }
                        }
                        watch
                    }
                    GenerationStep::Existing(future) => {
                        holders.watch_claimed_generation_future(request, future)?
                    }
                };
                match watch.state() {
                    GenerationStepState::Pending => self.pending.push(PendingStep {
                        position,
                        stage,
                        watch,
                    }),
                    GenerationStepState::Success => {}
                    GenerationStepState::Unavailable => request.mark_for_cancellation(),
                    GenerationStepState::Exceptional => {
                        anyhow::bail!("generation stage completed exceptionally")
                    }
                }
                continue;
            }

            if let Some(last) = self.pending.last() {
                match last.watch.state() {
                    GenerationStepState::Pending => {
                        return Ok(GenerationTaskPoll::Waiting {
                            position: last.position,
                            stage: last.stage,
                            watch: last.watch.clone(),
                        });
                    }
                    state => {
                        if budget == 0 {
                            return Ok(GenerationTaskPoll::Yielded);
                        }
                        budget -= 1;
                        self.pending.pop();
                        match state {
                            GenerationStepState::Success => {}
                            GenerationStepState::Unavailable => request.mark_for_cancellation(),
                            GenerationStepState::Exceptional => {
                                anyhow::bail!("generation stage completed exceptionally")
                            }
                            GenerationStepState::Pending => unreachable!(),
                        }
                        continue;
                    }
                }
            }

            if request.is_cancelled() || self.scheduled == Some(request.target()) {
                let cancelled = request.is_cancelled();
                let request = self.request.take().expect("task request exists");
                holders.finish_stage_generation(request)?;
                return Ok(GenerationTaskPoll::Finished { cancelled });
            }
            if budget == 0 {
                return Ok(GenerationTaskPoll::Yielded);
            }
            let target = request.target();
            let center = request.position();
            let next = match self.scheduled {
                None => GenerationStage::Empty,
                Some(GenerationStage::Empty) if !self.needs_generation => {
                    if target.can_load_without_generation(center, |position| {
                        worker.persisted_status(holders, position)
                    })? {
                        GenerationStage::Empty
                            .next()
                            .context("EMPTY has no successor")?
                    } else {
                        self.needs_generation = true;
                        GenerationStage::Empty
                    }
                }
                Some(stage) => stage.next().context("generation target has no successor")?,
            };
            self.layer = Some(Layer::new(center, target, next, self.needs_generation)?);
        }
    }
}

#[cfg(test)]
#[path = "generation_task_tests.rs"]
mod tests;
