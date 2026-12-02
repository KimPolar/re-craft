//! Advance one explicitly ordered feature pass while postprocessing is paused.

use super::*;
use native_session::worldgen::schedule::GenerationStage;

impl PreparedMissingNeighborStarts {
    /// A ready position is only a candidate; the caller must establish the
    /// actual feature and light-event order before scheduling it.
    pub(crate) fn feature_ready(&self, position: ChunkPos) -> bool {
        let batch = &self.paused.spawned.initialized.state.batch;
        self.live.terrain_joined
            && batch.schedule().ready(position, GenerationStage::Features)
            && batch
                .saved_stage(position)
                .is_none_or(|stage| stage < GenerationStage::Features)
    }

    /// Report ready candidates without claiming that their iteration order is
    /// the order used by Java's generation workers.
    pub(crate) fn ready_features(&self) -> Vec<ChunkPos> {
        let batch = &self.paused.spawned.initialized.state.batch;
        batch
            .schedule()
            .requirements()
            .map(|(position, _)| position)
            .filter(|&position| self.feature_ready(position))
            .collect()
    }

    fn run_feature_checked(
        &mut self,
        position: ChunkPos,
        check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<bool>> {
        anyhow::ensure!(
            self.feature_ready(position),
            "neighbor feature is not ready"
        );
        let inputs = self.inputs.clone();
        let PausedMissingPostprocessing { spawned, stage, .. } = self.paused.as_mut();
        let SpawnedMissingGeneration {
            initialized,
            spawns,
            ..
        } = spawned;
        let InitializedMissingGenerationLight { state, light } = initialized;
        let AssembledMissingGeneration {
            batch,
            generator,
            live,
            ..
        } = state;
        let AssembledGenerationLive::Observed { features, .. } = live else {
            anyhow::bail!("neighbor features require observed terrain and light")
        };
        generator.run_captured_features_during_postprocessing(
            batch,
            light,
            stage,
            spawns,
            features,
            position,
            inputs.spawn.captured(),
            inputs.captured(),
            check,
        )
    }
}

pub(crate) struct MissingNeighborFeatureStartError {
    pub prepared: PreparedMissingNeighborStarts,
    pub error: anyhow::Error,
}

pub(crate) enum MissingNeighborFeatureResult {
    Completed {
        prepared: PreparedMissingNeighborStarts,
        placements: Vec<bool>,
    },
    NeedsTickReplay {
        prepared: PreparedMissingNeighborStarts,
        placements: Vec<bool>,
    },
    Failed {
        prepared: PreparedMissingNeighborStarts,
        error: anyhow::Error,
        needs_tick_replay: bool,
    },
}

/// The requested order is supplied by the caller; this worker does not infer
/// Java's task order and never publishes its intermediate result.
pub(crate) struct MissingNeighborFeatureWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<(PreparedMissingNeighborStarts, Result<Vec<bool>>)>,
    finished: bool,
}

impl MissingNeighborFeatureWorker {
    pub fn start(
        prepared: PreparedMissingNeighborStarts,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
        position: ChunkPos,
    ) -> std::result::Result<Self, MissingNeighborFeatureStartError> {
        if !prepared.is_current(streamer, session, &inputs)
            || !prepared.feature_ready(position)
            || !prepared.paused.spawned.initialized.state.is_observed()
        {
            return Err(MissingNeighborFeatureStartError {
                prepared,
                error: anyhow::anyhow!("neighbor feature inputs are stale, unready or unobserved"),
            });
        }
        let observed = prepared.paused.spawned.initialized.state.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            prepared,
            move |mut prepared| {
                let stamp = prepared
                    .paused
                    .spawned
                    .initialized
                    .state
                    .observed
                    .stamp
                    .clone();
                let work = prepared.run_feature_checked(position, || {
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                        "neighbor feature was cancelled or became stale"
                    );
                    Ok(())
                });
                let _ = sender.send((prepared, work));
            },
            |task| {
                thread::Builder::new()
                    .name("missing-neighbor-feature".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(prepared, error)| MissingNeighborFeatureStartError {
            prepared,
            error: anyhow::Error::new(error).context("cannot start neighbor feature worker"),
        })?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingNeighborFeatureResult>> {
        if self.finished {
            return Ok(None);
        }
        let (prepared, result) = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("neighbor feature worker stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire)
            || !self.observed.is_current(streamer, session)
            || prepared.inputs != self.inputs
        {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("neighbor feature was cancelled or became stale");
        }
        let needs_tick_replay = if prepared.is_current(streamer, session, inputs) {
            false
        } else if prepared.can_replay_ticks(streamer, session, inputs) {
            true
        } else {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("live inputs changed during neighbor feature placement");
        };
        Ok(Some(match result {
            Ok(placements) if needs_tick_replay => MissingNeighborFeatureResult::NeedsTickReplay {
                prepared,
                placements,
            },
            Ok(placements) => MissingNeighborFeatureResult::Completed {
                prepared,
                placements,
            },
            Err(error) => MissingNeighborFeatureResult::Failed {
                prepared,
                error,
                needs_tick_replay,
            },
        }))
    }
}

impl Drop for MissingNeighborFeatureWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}
