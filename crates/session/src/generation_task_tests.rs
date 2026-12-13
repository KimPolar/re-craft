use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};

use super::*;
use crate::{
    distance_updates::DistanceUpdateDriver,
    loading_chunks::{LoadingLevelChange, unloaded_level},
    loading_holders::{GenerationRequest, LoadingHoldersOwner},
};

struct Worker {
    identity: GenerationTaskWorkerIdentity,
    owner: LoadingHoldersOwner,
    saved: GenerationStage,
    delayed: bool,
    loaded: BTreeMap<ChunkPos, GenerationStage>,
    pending: BTreeMap<ChunkPos, StartedGenerationStage>,
    order: Vec<ChunkPos>,
    counts: [u32; 10],
    generated: [u32; 10],
    calls: u32,
    digest: i64,
}

impl Worker {
    fn new(saved: GenerationStage, delayed: bool, holders: &LoadingHolders) -> Self {
        Self {
            identity: GenerationTaskWorkerIdentity::default(),
            owner: holders.owner(),
            saved,
            delayed,
            loaded: BTreeMap::new(),
            pending: BTreeMap::new(),
            order: Vec::new(),
            counts: [0; 10],
            generated: [0; 10],
            calls: 0,
            digest: 17,
        }
    }

    fn complete(&mut self, holders: &mut LoadingHolders, position: ChunkPos) -> Result<()> {
        let started = self
            .pending
            .remove(&position)
            .context("pending step missing")?;
        if started.stage() == GenerationStage::Empty {
            self.loaded.insert(position, self.saved);
        }
        holders.finish_generation_stage(&started, GenerationFutureResult::ProtoChunk)
    }
}

impl GenerationTaskWorker for Worker {
    fn identity(&self) -> &GenerationTaskWorkerIdentity {
        &self.identity
    }

    fn validate(&self, holders: &LoadingHolders) -> Result<()> {
        ensure!(
            holders.belongs_to_owner(&self.owner),
            "worker belongs to another world"
        );
        Ok(())
    }

    fn persisted_status(
        &mut self,
        _holders: &LoadingHolders,
        position: ChunkPos,
    ) -> Result<Option<GenerationStage>> {
        Ok(self.loaded.get(&position).copied())
    }

    fn start(
        &mut self,
        started: StartedGenerationStage,
        mode: GenerationStepMode,
    ) -> std::result::Result<GenerationDispatch, GenerationDispatchError> {
        let position = started.position();
        let stage = started.stage();
        let generation = mode == GenerationStepMode::Generation;
        self.counts[stage as usize] += 1;
        self.generated[stage as usize] += u32::from(generation);
        self.calls += 1;
        for value in [
            stage as i64,
            if generation { 1 } else { 0 },
            i64::from(position.x),
            i64::from(position.z),
        ] {
            self.digest = self.digest.wrapping_mul(31).wrapping_add(value);
        }
        if self.delayed {
            self.order.push(position);
            assert!(self.pending.insert(position, started).is_none());
            Ok(GenerationDispatch::Pending)
        } else {
            if stage == GenerationStage::Empty {
                self.loaded.insert(position, self.saved);
            }
            Ok(GenerationDispatch::Complete(
                started,
                GenerationFutureResult::ProtoChunk,
            ))
        }
    }
}

fn prepare(target: GenerationStage) -> Result<(LoadingHolders, GenerationTaskRunner, usize)> {
    let center = ChunkPos { x: 0, z: 0 };
    let radius = target.accumulated().len().saturating_sub(1) as i32;
    let mut holders = LoadingHolders::new()?;
    let mut count = 0;
    for x in -radius..=radius {
        for z in -radius..=radius {
            let identity = holders
                .schedule(LoadingLevelChange {
                    position: ChunkPos { x, z },
                    previous: unloaded_level(),
                    level: 33,
                })?
                .context("holder missing")?;
            holders.update_highest_allowed_status(identity)?;
            count += 1;
        }
    }
    holders.request_generation_stage(center, target)?;
    let Some(GenerationRequest::Stage(request)) = holders.next_generation_work() else {
        anyhow::bail!("stage request missing")
    };
    Ok((holders, GenerationTaskRunner::new(request), count))
}

fn values(values: &[u32; 10]) -> String {
    values
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn immediate_trace(saved: GenerationStage, budget: usize) -> Result<String> {
    let (mut holders, mut task, claimed) = prepare(GenerationStage::Biomes)?;
    let mut worker = Worker::new(saved, false, &holders);
    let mut finished = false;
    for _ in 0..10_000 {
        match task.poll(&mut holders, &mut worker, budget)? {
            GenerationTaskPoll::Yielded => {}
            GenerationTaskPoll::Waiting { .. } => anyhow::bail!("immediate work waited"),
            GenerationTaskPoll::StageBoundary { .. } => anyhow::bail!("unlimited work stopped"),
            GenerationTaskPoll::Finished { cancelled } => {
                ensure!(!cancelled, "immediate task was cancelled");
                finished = true;
                break;
            }
        }
    }
    ensure!(finished, "immediate task did not finish");
    let label = if saved == GenerationStage::Full {
        "load"
    } else {
        "generate"
    };
    Ok(format!(
        "{label}|{}|{}|{}|{}|{claimed}|true",
        worker.calls,
        worker.digest,
        values(&worker.counts),
        values(&worker.generated),
    ))
}

fn async_trace() -> Result<String> {
    let (mut holders, mut task, _) = prepare(GenerationStage::Light)?;
    let mut worker = Worker::new(GenerationStage::Full, true, &holders);
    let GenerationTaskPoll::Waiting {
        position,
        stage,
        watch,
    } = task.poll(&mut holders, &mut worker, usize::MAX)?
    else {
        anyhow::bail!("initial layer did not wait")
    };
    ensure!(
        worker.order.len() == 9,
        "initial loading layer is not 3 by 3"
    );
    ensure!(
        stage == GenerationStage::Empty,
        "initial stage is not EMPTY"
    );
    let last = *worker.order.last().context("last operation missing")?;
    ensure!(
        position == last && watch.state() == GenerationStepState::Pending,
        "wrong first wait"
    );
    for position in worker.order.clone().into_iter().take(8) {
        worker.complete(&mut holders, position)?;
    }
    let reverse_wait = matches!(
        task.poll(&mut holders, &mut worker, usize::MAX)?,
        GenerationTaskPoll::Waiting { position, .. } if position == last
    );
    task.cancel()?;
    let cancel_wait = matches!(
        task.poll(&mut holders, &mut worker, usize::MAX)?,
        GenerationTaskPoll::Waiting { position, .. } if position == last
    );
    let far = ChunkPos { x: 11, z: 11 };
    let identity = holders
        .schedule(LoadingLevelChange {
            position: far,
            previous: 33,
            level: unloaded_level(),
        })?
        .context("far holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    let retained = holders.retire_unloaded_holder(far).is_err();
    worker.complete(&mut holders, last)?;
    let finished = matches!(
        task.poll(&mut holders, &mut worker, usize::MAX)?,
        GenerationTaskPoll::Finished { cancelled: true }
    );
    let released = holders.retire_unloaded_holder(far)?;
    Ok(format!(
        "async|{}|{reverse_wait}|{cancel_wait}|{retained}|{finished}|{released}",
        worker.calls
    ))
}

#[test]
fn task_layers_keep_java_order_across_budgets_and_cancellation() -> Result<()> {
    let load = immediate_trace(GenerationStage::Full, usize::MAX)?;
    let generate = immediate_trace(GenerationStage::Empty, usize::MAX)?;
    for budget in [1, 7, 64] {
        assert_eq!(immediate_trace(GenerationStage::Full, budget)?, load);
        assert_eq!(immediate_trace(GenerationStage::Empty, budget)?, generate);
    }
    assert!(load.starts_with("load|4|"));
    assert!(generate.starts_with("generate|580|"));
    assert_eq!(async_trace()?, "async|9|true|true|true|true|true");
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn task_layers_match_java_loading_generation_and_wait_order() -> Result<()> {
    let expected = crate::worldgen::postprocessing_java_results(
        "GenerationTaskExecutionOracle",
        include_str!("../tests/java/GenerationTaskExecutionOracle.java"),
        &[],
    );
    assert_eq!(
        vec![
            immediate_trace(GenerationStage::Full, 7)?,
            immediate_trace(GenerationStage::Empty, 7)?,
            async_trace()?,
        ],
        expected
    );
    Ok(())
}

#[test]
fn cancelled_unstarted_task_releases_without_dispatching_work() -> Result<()> {
    let (mut holders, mut task, _) = prepare(GenerationStage::Empty)?;
    let mut worker = Worker::new(GenerationStage::Empty, false, &holders);
    assert!(matches!(
        task.poll(&mut holders, &mut worker, 0)?,
        GenerationTaskPoll::Yielded
    ));
    assert_eq!(worker.calls, 0);
    task.cancel()?;
    assert!(matches!(
        task.poll(&mut holders, &mut worker, 0)?,
        GenerationTaskPoll::Finished { cancelled: true }
    ));
    assert_eq!(worker.calls, 0);
    Ok(())
}

#[test]
fn stage_boundary_resumes_without_rescheduling_an_earlier_layer() -> Result<()> {
    let (mut holders, mut task, _) = prepare(GenerationStage::StructureStarts)?;
    let mut worker = Worker::new(GenerationStage::Full, false, &holders);
    assert!(matches!(
        task.poll_through(&mut holders, &mut worker, 8, GenerationStage::Empty)?,
        GenerationTaskPoll::StageBoundary {
            next: GenerationStage::StructureStarts
        }
    ));
    assert_eq!(worker.counts[GenerationStage::Empty as usize], 1);
    assert_eq!(worker.counts[GenerationStage::StructureStarts as usize], 0);
    assert!(matches!(
        task.poll(&mut holders, &mut worker, 8)?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    assert_eq!(worker.counts[GenerationStage::Empty as usize], 1);
    assert_eq!(worker.counts[GenerationStage::StructureStarts as usize], 1);
    Ok(())
}

#[test]
fn exceptional_worker_result_fails_without_publishing_a_holder_future() -> Result<()> {
    let (mut holders, mut task, _) = prepare(GenerationStage::Empty)?;
    let mut worker = Worker::new(GenerationStage::Empty, true, &holders);
    let GenerationTaskPoll::Waiting {
        position, watch, ..
    } = task.poll(&mut holders, &mut worker, 8)?
    else {
        anyhow::bail!("task did not wait for EMPTY")
    };
    let started = worker
        .pending
        .get(&position)
        .context("worker token missing")?;
    holders.fail_generation_stage(started)?;
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(
        holders
            .finish_generation_stage(started, GenerationFutureResult::ProtoChunk)
            .is_err()
    );
    assert!(task.poll(&mut holders, &mut worker, 8).is_err());
    assert!(task.poll(&mut holders, &mut worker, 8).is_err());
    Ok(())
}

#[test]
fn shared_stage_waits_for_the_correct_future_when_cancelled_or_demoted() -> Result<()> {
    for demote in [false, true] {
        let center = ChunkPos { x: 0, z: 0 };
        let (mut holders, mut first, _) = prepare(GenerationStage::Empty)?;
        let mut worker = Worker::new(GenerationStage::Empty, true, &holders);
        let GenerationTaskPoll::Waiting {
            watch: started_watch,
            ..
        } = first.poll(&mut holders, &mut worker, usize::MAX)?
        else {
            anyhow::bail!("first task did not wait for its started operation")
        };

        holders.request_generation_stage(center, GenerationStage::StructureStarts)?;
        let Some(GenerationRequest::Stage(request)) = holders.next_generation_work() else {
            anyhow::bail!("replacement task missing")
        };
        let mut second = GenerationTaskRunner::new(request);
        let GenerationTaskPoll::Waiting {
            watch: shared_watch,
            ..
        } = second.poll(&mut holders, &mut worker, usize::MAX)?
        else {
            anyhow::bail!("replacement task did not wait for the shared holder future")
        };
        assert_eq!(worker.calls, 1);
        assert_eq!(started_watch.state(), GenerationStepState::Pending);
        assert_eq!(shared_watch.state(), GenerationStepState::Pending);

        if demote {
            let identity = holders
                .schedule(LoadingLevelChange {
                    position: center,
                    previous: 33,
                    level: unloaded_level(),
                })?
                .context("demoted holder missing")?;
            holders.update_highest_allowed_status(identity)?;
            assert_eq!(shared_watch.state(), GenerationStepState::Unavailable);
            assert!(matches!(
                second.poll(&mut holders, &mut worker, usize::MAX)?,
                GenerationTaskPoll::Finished { cancelled: true }
            ));
            assert!(holders.retire_unloaded_holder(center).is_err());
        } else {
            second.cancel()?;
            assert!(matches!(
                second.poll(&mut holders, &mut worker, usize::MAX)?,
                GenerationTaskPoll::Waiting { .. }
            ));
        }
        assert_eq!(started_watch.state(), GenerationStepState::Pending);
        assert!(matches!(
            first.poll(&mut holders, &mut worker, usize::MAX)?,
            GenerationTaskPoll::Waiting { .. }
        ));

        worker.complete(&mut holders, center)?;
        assert_eq!(started_watch.state(), GenerationStepState::Success);
        if !demote {
            assert_eq!(shared_watch.state(), GenerationStepState::Success);
            assert!(matches!(
                second.poll(&mut holders, &mut worker, usize::MAX)?,
                GenerationTaskPoll::Finished { cancelled: true }
            ));
        } else {
            assert_eq!(shared_watch.state(), GenerationStepState::Unavailable);
        }
        assert!(matches!(
            first.poll(&mut holders, &mut worker, usize::MAX)?,
            GenerationTaskPoll::Finished { cancelled: true }
        ));
        if demote {
            assert!(holders.retire_unloaded_holder(center)?);
        }
    }
    Ok(())
}

#[test]
fn task_rejects_another_world_or_replacement_worker_before_dispatch() -> Result<()> {
    let (mut holders, mut task, _) = prepare(GenerationStage::Empty)?;
    let foreign = LoadingHolders::new()?;
    let mut wrong_world = Worker::new(GenerationStage::Empty, false, &foreign);
    assert!(task.poll(&mut holders, &mut wrong_world, 1).is_err());
    assert_eq!(wrong_world.calls, 0);

    let (mut holders, mut task, _) = prepare(GenerationStage::Empty)?;
    let mut original = Worker::new(GenerationStage::Empty, false, &holders);
    let mut replacement = Worker::new(GenerationStage::Empty, false, &holders);
    assert!(matches!(
        task.poll(&mut holders, &mut original, 0)?,
        GenerationTaskPoll::Yielded
    ));
    assert!(task.poll(&mut holders, &mut replacement, 1).is_err());
    assert_eq!(replacement.calls, 0);
    Ok(())
}
