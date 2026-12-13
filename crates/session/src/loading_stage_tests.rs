use anyhow::{Context, Result, ensure};

use super::*;
use crate::accessible_chunk::AccessibleState;

fn single_holder(level: u8) -> Result<(LoadingHolders, HolderIdentity, ChunkPos)> {
    let position = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new()?;
    let identity = holders
        .schedule(LoadingLevelChange {
            position,
            previous: unloaded_level(),
            level,
        })?
        .context("holder was not created")?;
    holders.update_highest_allowed_status(identity)?;
    populate_neighborhood(&mut holders, position, 11)?;
    Ok((holders, identity, position))
}

fn populate_neighborhood(
    holders: &mut LoadingHolders,
    center: ChunkPos,
    radius: i32,
) -> Result<()> {
    for x in center.x - radius..=center.x + radius {
        for z in center.z - radius..=center.z + radius {
            let position = ChunkPos { x, z };
            if holders.holders.contains_key(&position) {
                continue;
            }
            let identity = holders
                .schedule(LoadingLevelChange {
                    position,
                    previous: unloaded_level(),
                    level: unloaded_level() - 1,
                })?
                .context("neighbor holder was not created")?;
            holders.update_highest_allowed_status(identity)?;
        }
    }
    Ok(())
}

fn change_level(
    holders: &mut LoadingHolders,
    identity: HolderIdentity,
    position: ChunkPos,
    previous: u8,
    level: u8,
) -> Result<()> {
    ensure!(
        holders.schedule(LoadingLevelChange {
            position,
            previous,
            level,
        })? == Some(identity),
        "holder identity changed"
    );
    holders.update_highest_allowed_status(identity)
}

struct TaskRecord {
    target: GenerationStage,
    signal: Arc<AtomicBool>,
    request: Option<GenerationRequest>,
}

#[derive(Default)]
struct TaskTrace(Vec<TaskRecord>);

impl TaskTrace {
    fn take_new(&mut self, holders: &mut LoadingHolders) {
        while let Some(request) = holders.next_generation_work() {
            let (_, _, target) = request.identity();
            let signal = match &request {
                GenerationRequest::Full(request) => Arc::clone(&request.read_permit.0),
                GenerationRequest::Stage(request) => Arc::clone(&request.cancelled),
            };
            self.0.push(TaskRecord {
                target,
                signal,
                request: Some(request),
            });
        }
    }

    fn release_cancelled(&mut self, holders: &mut LoadingHolders, index: usize) -> Result<()> {
        match self.0[index]
            .request
            .take()
            .context("task already released")?
        {
            GenerationRequest::Full(request) => {
                holders.discard_unneeded_generation_request(request)
            }
            GenerationRequest::Stage(request) => holders.finish_stage_generation(request),
        }
    }

    fn row(&self, name: &str, holders: &LoadingHolders, position: ChunkPos) -> String {
        let tasks = self
            .0
            .iter()
            .map(|task| {
                format!(
                    "{}:{}",
                    task.target.id(),
                    task.signal.load(Ordering::Acquire)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let current = holders.holders[&position]
            .generation_task
            .as_ref()
            .map_or("none", |task| task.target.id());
        format!("{name}|{tasks}|{current}")
    }
}

fn start_through(
    holders: &mut LoadingHolders,
    position: ChunkPos,
    target: GenerationStage,
    leave_last_running: bool,
) -> Result<Option<StartedGenerationStage>> {
    for stage in GenerationStage::ALL.into_iter().take(target as usize + 1) {
        let step = holders
            .begin_generation_stage(position, stage)?
            .context("stage holder missing")?;
        let GenerationStep::Started(started) = step else {
            anyhow::bail!("generation stage was not started")
        };
        if stage == target && leave_last_running {
            return Ok(Some(started));
        }
        let result = if stage == GenerationStage::Full {
            GenerationFutureResult::LevelChunk
        } else {
            GenerationFutureResult::ProtoChunk
        };
        holders.finish_generation_stage(&started, result)?;
    }
    Ok(None)
}

fn scheduling_trace() -> Result<Vec<String>> {
    use GenerationStage::{Biomes, Full, InitializeLight, Terrain};

    let mut rows = Vec::new();
    let (mut holders, identity, position) = single_holder(33)?;
    let mut trace = TaskTrace::default();
    holders.request_generation_stage(position, InitializeLight)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("init", &holders, position));
    holders.request_generation_stage(position, Biomes)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("lower", &holders, position));
    holders.request_generation_stage(position, Full)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("promote", &holders, position));
    trace.release_cancelled(&mut holders, 0)?;
    rows.push(trace.row("remove-old", &holders, position));
    change_level(&mut holders, identity, position, 33, 34)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("demote-init", &holders, position));
    change_level(&mut holders, identity, position, 34, 35)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("demote-biomes", &holders, position));
    change_level(&mut holders, identity, position, 35, 45)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("demote-none", &holders, position));
    change_level(&mut holders, identity, position, 45, 33)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("promote-level", &holders, position));
    holders.request_generation_stage(position, Full)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("request-again", &holders, position));

    for (label, started) in [
        ("started-init", InitializeLight),
        ("started-terrain", Terrain),
    ] {
        let (mut holders, identity, position) = single_holder(33)?;
        let mut trace = TaskTrace::default();
        holders.request_generation_stage(position, InitializeLight)?;
        trace.take_new(&mut holders);
        holders.request_generation_stage(position, Full)?;
        trace.take_new(&mut holders);
        let _running =
            start_through(&mut holders, position, started, true)?.context("stage did not start")?;
        change_level(&mut holders, identity, position, 33, 34)?;
        trace.take_new(&mut holders);
        rows.push(trace.row(label, &holders, position));
    }

    let (mut holders, identity, position) = single_holder(33)?;
    let mut trace = TaskTrace::default();
    holders.request_generation_stage(position, Full)?;
    trace.take_new(&mut holders);
    change_level(&mut holders, identity, position, 33, 34)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("only-full", &holders, position));

    let (mut holders, _, position) = single_holder(33)?;
    let mut trace = TaskTrace::default();
    holders.request_generation_stage(position, InitializeLight)?;
    trace.take_new(&mut holders);
    let _ = start_through(&mut holders, position, InitializeLight, false)?;
    holders.request_generation_stage(position, InitializeLight)?;
    trace.take_new(&mut holders);
    rows.push(trace.row("completed-request", &holders, position));
    Ok(rows)
}

#[test]
fn stage_tasks_replace_only_the_work_java_requires() -> Result<()> {
    let actual = scheduling_trace()?;
    assert_eq!(actual.len(), 13);
    assert_eq!(
        actual[3],
        "remove-old|minecraft:initialize_light:true,minecraft:full:false|minecraft:full"
    );
    assert_eq!(
        actual[9],
        "started-init|minecraft:initialize_light:true,minecraft:full:true|none"
    );
    assert_eq!(
        actual[10],
        "started-terrain|minecraft:initialize_light:true,minecraft:full:true,minecraft:initialize_light:false|minecraft:initialize_light"
    );
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn stage_task_scheduling_matches_java() -> Result<()> {
    let java = crate::worldgen::postprocessing_java_results(
        "GenerationTaskSchedulingOracle",
        include_str!("../tests/java/GenerationTaskSchedulingOracle.java"),
        &[],
    );
    for actual in scheduling_trace()? {
        let label = actual.split('|').next().context("trace label missing")?;
        let expected = java
            .iter()
            .find(|line| line.starts_with(&format!("{label}|")))
            .with_context(|| format!("Java trace {label} missing"))?;
        assert_eq!(&actual, expected);
    }
    Ok(())
}

#[test]
fn accessible_future_waits_for_real_holder_stage_results() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new()?;
    for (position, _) in accessible_dependencies(center) {
        let level = if position == center { 33 } else { 34 };
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level,
            })?
            .context("accessible holder missing")?;
        holders.update_highest_allowed_status(identity)?;
    }
    populate_neighborhood(&mut holders, center, 12)?;
    let accessible = AccessibleRequestId(91);
    holders.start_accessible(accessible, center)?;
    assert_eq!(
        holders.preparations.accessible_state(accessible),
        Some(AccessibleState::Waiting)
    );
    assert!(holders.next_generation_request().is_none());
    let mut completed = 0;
    while let Some(request) = holders.next_generation_work() {
        assert_eq!(
            holders.preparations.accessible_state(accessible),
            Some(AccessibleState::Waiting)
        );
        let (position, _, target) = request.identity();
        let _ = start_through(&mut holders, position, target, false)?;
        match request {
            GenerationRequest::Full(_) => anyhow::bail!("staged task reached the saved reader"),
            GenerationRequest::Stage(request) => holders.finish_stage_generation(request)?,
        }
        completed += 1;
    }
    assert_eq!(completed, 9);
    assert_eq!(
        holders.preparations.accessible_state(accessible),
        Some(AccessibleState::Available)
    );
    Ok(())
}

#[test]
fn accessible_future_rejects_unverified_legacy_full_without_starting_neighbors() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new()?;
    for (position, _) in accessible_dependencies(center) {
        let level = if position == center { 33 } else { 34 };
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level,
            })?
            .context("accessible holder missing")?;
        holders.update_highest_allowed_status(identity)?;
    }
    populate_neighborhood(&mut holders, center, 12)?;
    holders.request_generation_stage(center, GenerationStage::Full)?;
    let read = holders
        .next_generation_request()
        .context("legacy FULL read missing")?;
    assert!(holders.complete_full_generation(read)?);
    let accessible = AccessibleRequestId(92);
    assert!(holders.start_accessible(accessible, center).is_err());
    assert_eq!(holders.preparations.accessible_state(accessible), None);
    assert!(holders.next_generation_work().is_none());
    Ok(())
}

#[test]
fn accessible_future_rejects_a_missing_task_neighborhood_before_scheduling() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new()?;
    for (position, _) in accessible_dependencies(center) {
        let level = if position == center { 33 } else { 34 };
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level,
            })?
            .context("accessible holder missing")?;
        holders.update_highest_allowed_status(identity)?;
    }
    let request = AccessibleRequestId(93);
    assert!(holders.start_accessible(request, center).is_err());
    assert_eq!(holders.preparations.accessible_state(request), None);
    assert!(holders.requests.is_empty());
    assert!(holders.holders.values().all(|holder| {
        !holder.staged_generation
            && holder.generation_task.is_none()
            && holder.generation_claim.is_none()
    }));
    Ok(())
}

#[test]
fn cancelled_stage_finishes_the_repromoted_holder_future() -> Result<()> {
    let (mut holders, identity, position) = single_holder(33)?;
    let original = holders
        .request_generation_stage(position, GenerationStage::InitializeLight)?
        .context("original stage missing")?;
    let GenerationRequest::Stage(old_task) = holders
        .next_generation_work()
        .context("original task missing")?
    else {
        anyhow::bail!("wrong task type")
    };
    let running = start_through(
        &mut holders,
        position,
        GenerationStage::InitializeLight,
        true,
    )?
    .context("stage did not start")?;
    change_level(&mut holders, identity, position, 33, 35)?;
    assert!(old_task.is_cancelled());
    change_level(&mut holders, identity, position, 35, 34)?;
    let replacement = holders
        .request_generation_stage(position, GenerationStage::InitializeLight)?
        .context("replacement stage missing")?;
    assert_ne!(original.id, replacement.id);
    let Some(GenerationStep::Existing(waiting)) =
        holders.begin_generation_stage(position, GenerationStage::InitializeLight)?
    else {
        anyhow::bail!("started stage was not shared")
    };
    assert_eq!(waiting.id, replacement.id);
    assert!(waiting.result.is_none());
    holders.finish_generation_stage(&running, GenerationFutureResult::ProtoChunk)?;
    let Some(GenerationStep::Existing(completed)) =
        holders.begin_generation_stage(position, GenerationStage::InitializeLight)?
    else {
        anyhow::bail!("completed stage was not shared")
    };
    assert_eq!(completed.id, replacement.id);
    assert_eq!(completed.result, Some(GenerationFutureResult::ProtoChunk));
    holders.finish_stage_generation(old_task)?;
    let GenerationRequest::Stage(new_task) = holders
        .next_generation_work()
        .context("replacement task missing")?
    else {
        anyhow::bail!("wrong replacement task")
    };
    holders.finish_stage_generation(new_task)?;
    Ok(())
}

#[test]
fn running_stage_keeps_its_holder_until_late_completion() -> Result<()> {
    let (mut holders, identity, position) = single_holder(33)?;
    holders.request_generation_stage(position, GenerationStage::InitializeLight)?;
    let GenerationRequest::Stage(task) = holders.next_generation_work().context("task missing")?
    else {
        anyhow::bail!("wrong task type")
    };
    let running = start_through(
        &mut holders,
        position,
        GenerationStage::InitializeLight,
        true,
    )?
    .context("stage did not start")?;
    change_level(&mut holders, identity, position, 33, unloaded_level())?;
    holders.finish_stage_generation(task)?;
    assert!(holders.retire_unloaded_holder(position).is_err());
    holders.finish_generation_stage(&running, GenerationFutureResult::ProtoChunk)?;
    assert!(holders.retire_unloaded_holder(position)?);
    let replacement = holders
        .schedule(LoadingLevelChange {
            position,
            previous: unloaded_level(),
            level: 33,
        })?
        .context("replacement holder missing")?;
    holders.update_highest_allowed_status(replacement)?;
    assert!(
        holders
            .finish_generation_stage(&running, GenerationFutureResult::ProtoChunk)
            .is_err()
    );
    Ok(())
}

#[test]
fn real_full_stage_is_not_replaced_by_a_saved_read() -> Result<()> {
    let (mut holders, _, position) = single_holder(33)?;
    holders.request_generation_stage(position, GenerationStage::Full)?;
    let read = holders
        .next_generation_request()
        .context("FULL read missing")?;
    let permit = read.read_permit();
    let _ = start_through(&mut holders, position, GenerationStage::Spawn, false)?;
    assert!(!permit.is_active());
    assert!(holders.next_generation_request().is_none());
    let Some(GenerationStep::Started(full)) =
        holders.begin_generation_stage(position, GenerationStage::Full)?
    else {
        anyhow::bail!("FULL stage did not start")
    };
    assert!(!holders.generation_request_needed(&read)?);
    assert!(!holders.complete_full_generation(read)?);
    assert!(!permit.is_active());
    assert_ne!(holders.full_result(position), Some(FullFutureResult::Full));
    holders.finish_generation_stage(&full, GenerationFutureResult::LevelChunk)?;
    assert_eq!(holders.full_result(position), Some(FullFutureResult::Full));
    let Some(GenerationRequest::Stage(task)) = holders.next_generation_work() else {
        anyhow::bail!("staged FULL task missing")
    };
    assert_eq!(task.target(), GenerationStage::Full);
    holders.finish_stage_generation(task)?;
    Ok(())
}

#[test]
fn full_conversion_replaces_prior_futures_only_when_requested() -> Result<()> {
    for converted in [false, true] {
        let (mut holders, _, position) = single_holder(33)?;
        let earlier_result = if converted {
            GenerationFutureResult::ProtoChunk
        } else {
            GenerationFutureResult::ImposterProtoChunk
        };
        for stage in GenerationStage::ALL
            .into_iter()
            .take(GenerationStage::Spawn as usize + 1)
        {
            let Some(GenerationStep::Started(started)) =
                holders.begin_generation_stage(position, stage)?
            else {
                anyhow::bail!("generation stage did not start")
            };
            holders.finish_generation_stage(&started, earlier_result)?;
        }
        let old_empty = holders
            .request_generation_stage(position, GenerationStage::Empty)?
            .context("EMPTY future missing")?;
        let old_light = holders
            .request_generation_stage(position, GenerationStage::InitializeLight)?
            .context("INITIALIZE_LIGHT future missing")?;
        let old_full = holders
            .request_generation_stage(position, GenerationStage::Full)?
            .context("FULL future missing")?;
        let Some(GenerationStep::Started(full)) =
            holders.begin_generation_stage(position, GenerationStage::Full)?
        else {
            anyhow::bail!("FULL stage did not start")
        };
        if converted {
            holders.replace_generation_proto_chunks(&full)?;
        }
        let new_empty = holders
            .request_generation_stage(position, GenerationStage::Empty)?
            .context("EMPTY future missing after FULL")?;
        let new_light = holders
            .request_generation_stage(position, GenerationStage::InitializeLight)?
            .context("INITIALIZE_LIGHT future missing after FULL")?;
        let new_full = holders
            .request_generation_stage(position, GenerationStage::Full)?
            .context("FULL future missing after conversion")?;
        assert_eq!(old_full.id, new_full.id);
        assert_eq!(new_full.result, None);
        if converted {
            assert_ne!(old_empty.id, new_empty.id);
            assert_ne!(old_light.id, new_light.id);
            assert_eq!(new_empty.id, new_light.id);
            assert_eq!(
                new_empty.result,
                Some(GenerationFutureResult::ImposterProtoChunk)
            );
            assert_eq!(old_empty.result, Some(GenerationFutureResult::ProtoChunk));
        } else {
            assert_eq!(old_empty.id, new_empty.id);
            assert_eq!(old_light.id, new_light.id);
            assert_eq!(
                new_empty.result,
                Some(GenerationFutureResult::ImposterProtoChunk)
            );
        }
        holders.finish_generation_stage(&full, GenerationFutureResult::LevelChunk)?;
        assert!(holders.replace_generation_proto_chunks(&full).is_err());
    }
    Ok(())
}

#[test]
fn legacy_full_read_does_not_invent_stage_history() -> Result<()> {
    let (mut holders, identity, position) = single_holder(33)?;
    holders.request_generation_stage(position, GenerationStage::Full)?;
    let read = holders
        .next_generation_request()
        .context("FULL read missing")?;
    assert!(holders.complete_full_generation(read)?);
    assert!(
        holders
            .begin_generation_stage(position, GenerationStage::Empty)
            .is_err()
    );
    change_level(&mut holders, identity, position, 33, 34)?;
    assert!(
        holders
            .begin_generation_stage(position, GenerationStage::Empty)
            .is_err()
    );
    assert!(
        holders
            .request_generation_stage(position, GenerationStage::InitializeLight)
            .is_err()
    );
    Ok(())
}

#[test]
fn a_started_stage_can_retry_an_invalid_result_without_losing_ownership() -> Result<()> {
    let (mut holders, _, position) = single_holder(33)?;
    assert!(
        holders
            .begin_generation_stage(position, GenerationStage::Biomes)
            .is_err()
    );
    let Some(GenerationStep::Started(empty)) =
        holders.begin_generation_stage(position, GenerationStage::Empty)?
    else {
        anyhow::bail!("EMPTY stage did not start")
    };
    assert!(holders.replace_generation_proto_chunks(&empty).is_err());
    assert!(
        holders
            .finish_generation_stage(&empty, GenerationFutureResult::Unavailable)
            .is_err()
    );
    holders.finish_generation_stage(&empty, GenerationFutureResult::ProtoChunk)?;
    assert!(
        holders
            .finish_generation_stage(&empty, GenerationFutureResult::ProtoChunk)
            .is_err()
    );
    Ok(())
}

fn claim_count(holders: &LoadingHolders, position: ChunkPos) -> usize {
    holders.holders[&position]
        .generation_claim
        .as_ref()
        .map_or(0, |claim| Arc::strong_count(claim) - 1)
}

fn claim_trace() -> Result<Vec<String>> {
    let mut rows = Vec::new();
    for target in GenerationStage::ALL {
        let (mut holders, _, center) = single_holder(33)?;
        holders.enable_staged_generation(center)?;
        holders.request_generation_stage(center, target)?;
        let Some(GenerationRequest::Stage(task)) = holders.next_generation_work() else {
            anyhow::bail!("stage task missing")
        };
        let first = ChunkPos {
            x: task.neighborhood.min_x,
            z: task.neighborhood.min_z,
        };
        let last = ChunkPos {
            x: first.x + task.neighborhood.width as i32 - 1,
            z: first.z + task.neighborhood.width as i32 - 1,
        };
        let count = task.neighborhood.holders.len();
        let claimed = task
            .neighborhood
            .holders
            .iter()
            .all(|claim| Arc::strong_count(claim) == 2);
        holders.finish_stage_generation(task)?;
        let released = target
            .generation_layer_positions(GenerationStage::Empty, center)?
            .all(|position| claim_count(&holders, position) == 0);
        rows.push(format!(
            "{}|{count}|{},{}|{},{}|{claimed}|{released}",
            target.id(),
            first.x,
            first.z,
            last.x,
            last.z
        ));
    }

    let (mut holders, _, left) = single_holder(33)?;
    let right = ChunkPos { x: 1, z: 0 };
    let identity = holders.holders[&right].identity;
    change_level(&mut holders, identity, right, unloaded_level() - 1, 33)?;
    populate_neighborhood(&mut holders, right, 11)?;
    for position in [left, right] {
        holders.enable_staged_generation(position)?;
        holders.request_generation_stage(position, GenerationStage::Full)?;
    }
    let Some(GenerationRequest::Stage(left_task)) = holders.next_generation_work() else {
        anyhow::bail!("left task missing")
    };
    let Some(GenerationRequest::Stage(right_task)) = holders.next_generation_work() else {
        anyhow::bail!("right task missing")
    };
    let before = [
        claim_count(&holders, left),
        claim_count(&holders, ChunkPos { x: -11, z: 0 }),
        claim_count(&holders, ChunkPos { x: 12, z: 0 }),
    ];
    holders.finish_stage_generation(left_task)?;
    let after_left = [
        claim_count(&holders, left),
        claim_count(&holders, ChunkPos { x: -11, z: 0 }),
        claim_count(&holders, ChunkPos { x: 12, z: 0 }),
    ];
    holders.finish_stage_generation(right_task)?;
    rows.push(format!(
        "overlap|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        holders.holders.len(),
        before[0],
        before[1],
        before[2],
        after_left[0],
        after_left[1],
        after_left[2],
        claim_count(&holders, left),
        claim_count(&holders, ChunkPos { x: 12, z: 0 }),
    ));
    Ok(rows)
}

#[test]
fn stage_tasks_retain_overlapping_holder_neighborhoods() -> Result<()> {
    let trace = claim_trace()?;
    assert!(
        trace
            .iter()
            .any(|row| row == "minecraft:empty|1|0,0|0,0|true|true")
    );
    assert!(
        trace
            .iter()
            .any(|row| row == "minecraft:full|529|-11,-11|11,11|true|true")
    );
    assert!(trace.iter().any(|row| row == "overlap|552|2|1|1|1|0|1|0|0"));
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn stage_task_neighborhood_claims_match_java() -> Result<()> {
    let expected = crate::worldgen::postprocessing_java_results(
        "GenerationTaskClaimOracle",
        include_str!("../tests/java/GenerationTaskClaimOracle.java"),
        &[],
    );
    assert_eq!(claim_trace()?, expected);
    Ok(())
}

#[test]
fn cancelled_task_retains_the_neighborhood_until_its_started_stage_finishes() -> Result<()> {
    let (mut holders, identity, center) = single_holder(33)?;
    holders.request_generation_stage(center, GenerationStage::InitializeLight)?;
    let Some(GenerationRequest::Stage(task)) = holders.next_generation_work() else {
        anyhow::bail!("stage task missing")
    };
    let Some(GenerationStep::Started(started)) =
        holders.begin_claimed_generation_stage(&task, center, GenerationStage::Empty)?
    else {
        anyhow::bail!("EMPTY stage did not start")
    };
    let far = ChunkPos { x: 10, z: 10 };
    let far_identity = holders.holders[&far].identity;
    change_level(
        &mut holders,
        far_identity,
        far,
        unloaded_level() - 1,
        unloaded_level(),
    )?;
    assert!(holders.retire_unloaded_holder(far).is_err());
    change_level(&mut holders, identity, center, 33, unloaded_level())?;
    assert!(task.is_cancelled());
    assert!(
        holders
            .begin_claimed_generation_stage(&task, center, GenerationStage::Empty)
            .is_err()
    );
    holders.finish_stage_generation(task)?;
    assert_eq!(claim_count(&holders, far), 1);
    assert!(holders.retire_unloaded_holder(far).is_err());
    holders.finish_generation_stage(&started, GenerationFutureResult::ProtoChunk)?;
    assert_eq!(claim_count(&holders, far), 0);
    assert!(holders.retire_unloaded_holder(far)?);
    Ok(())
}

#[test]
fn missing_stage_neighbors_do_not_cancel_a_legacy_full_read() -> Result<()> {
    let mut holders = LoadingHolders::new()?;
    let center = ChunkPos { x: 0, z: 0 };
    let identity = holders
        .schedule(LoadingLevelChange {
            position: center,
            previous: unloaded_level(),
            level: 33,
        })?
        .context("holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    holders.request_generation_stage(center, GenerationStage::Full)?;
    let read = holders
        .next_generation_request()
        .context("FULL read missing")?;
    let permit = read.read_permit();
    assert!(
        holders
            .begin_generation_stage(center, GenerationStage::Empty)
            .is_err()
    );
    assert!(permit.is_active());
    assert!(holders.generation_request_needed(&read)?);
    assert!(!holders.holders[&center].staged_generation);
    assert!(holders.complete_full_generation(read)?);
    Ok(())
}

#[test]
fn cancelled_queued_task_releases_its_neighborhood_on_dispatch() -> Result<()> {
    let (mut holders, identity, center) = single_holder(33)?;
    holders.request_generation_stage(center, GenerationStage::InitializeLight)?;
    let far = ChunkPos { x: 10, z: 10 };
    assert_eq!(claim_count(&holders, far), 1);
    change_level(&mut holders, identity, center, 33, unloaded_level())?;
    assert_eq!(claim_count(&holders, far), 1);
    assert!(holders.next_generation_work().is_none());
    assert_eq!(claim_count(&holders, far), 0);
    Ok(())
}

fn shared_layer_trace(demote: bool) -> Result<String> {
    let (mut holders, identity, center) = single_holder(33)?;
    let requested = holders
        .request_generation_stage(center, GenerationStage::Empty)?
        .context("EMPTY future missing")?;
    let Some(GenerationRequest::Stage(first)) = holders.next_generation_work() else {
        anyhow::bail!("first stage task missing")
    };
    let Some(GenerationStep::Started(started)) =
        holders.begin_claimed_generation_stage(&first, center, GenerationStage::Empty)?
    else {
        anyhow::bail!("first task did not start EMPTY")
    };
    holders.request_generation_stage(center, GenerationStage::StructureStarts)?;
    assert!(first.is_cancelled());
    let Some(GenerationRequest::Stage(second)) = holders.next_generation_work() else {
        anyhow::bail!("second stage task missing")
    };
    let Some(GenerationStep::Existing(shared)) =
        holders.begin_claimed_generation_stage(&second, center, GenerationStage::Empty)?
    else {
        anyhow::bail!("second task did not share EMPTY")
    };
    assert_eq!(shared.id, requested.id);
    assert_eq!(shared.result, None);
    if demote {
        change_level(&mut holders, identity, center, 33, unloaded_level())?;
    } else {
        holders.holders[&center]
            .generation_task
            .as_ref()
            .context("second task is not current")?
            .read_cancelled
            .store(true, Ordering::Release);
    }
    let first_done =
        holders.holders[&center].started_stages & stage_bit(GenerationStage::Empty) == 0;
    let second_done = !holders.generation_waits.contains_key(&shared.id.0);
    let mut second = Some(second);
    let second_stopped = if second_done {
        holders.finish_stage_generation(second.take().expect("second task exists"))?;
        true
    } else {
        false
    };
    let after_second = claim_count(&holders, center);
    let first_waiting =
        holders.holders[&center].started_stages & stage_bit(GenerationStage::Empty) != 0;
    holders.finish_generation_stage(&started, GenerationFutureResult::ProtoChunk)?;
    if let Some(second) = second {
        holders.finish_stage_generation(second)?;
    }
    let after_second_finished = claim_count(&holders, center);
    holders.finish_stage_generation(first)?;
    let remaining = claim_count(&holders, center);
    Ok(format!(
        "{}|1|true|{first_done}|{second_done}|{second_stopped}|{after_second}|{first_waiting}|true|{after_second_finished}|true|{remaining}",
        if demote { "demote" } else { "cancel" }
    ))
}

#[test]
fn shared_layer_waits_release_when_the_actual_future_completes() -> Result<()> {
    assert_eq!(
        shared_layer_trace(false)?,
        "cancel|1|true|false|false|false|2|true|true|1|true|0"
    );
    assert_eq!(
        shared_layer_trace(true)?,
        "demote|1|true|false|true|true|1|true|true|1|true|0"
    );
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn shared_layer_waits_match_java_task_cancellation_and_demotion() -> Result<()> {
    let expected = crate::worldgen::postprocessing_java_results(
        "GenerationTaskLayerOracle",
        include_str!("../tests/java/GenerationTaskLayerOracle.java"),
        &[],
    );
    assert_eq!(
        vec![shared_layer_trace(false)?, shared_layer_trace(true)?],
        expected
    );
    Ok(())
}

#[test]
fn shared_future_keeps_a_task_neighborhood_until_completion_even_if_released_early() -> Result<()> {
    let (mut holders, _, center) = single_holder(33)?;
    holders.request_generation_stage(center, GenerationStage::Empty)?;
    let Some(GenerationRequest::Stage(first)) = holders.next_generation_work() else {
        anyhow::bail!("first task missing")
    };
    let Some(GenerationStep::Started(started)) =
        holders.begin_claimed_generation_stage(&first, center, GenerationStage::Empty)?
    else {
        anyhow::bail!("first stage did not start")
    };
    holders.request_generation_stage(center, GenerationStage::StructureStarts)?;
    let Some(GenerationRequest::Stage(second)) = holders.next_generation_work() else {
        anyhow::bail!("second task missing")
    };
    let Some(GenerationStep::Existing(shared)) =
        holders.begin_claimed_generation_stage(&second, center, GenerationStage::Empty)?
    else {
        anyhow::bail!("second task did not share the stage")
    };
    assert_eq!(claim_count(&holders, center), 2);
    holders.finish_stage_generation(second)?;
    assert!(holders.generation_waits.contains_key(&shared.id.0));
    assert_eq!(claim_count(&holders, center), 2);
    holders.finish_generation_stage(&started, GenerationFutureResult::ProtoChunk)?;
    assert!(!holders.generation_waits.contains_key(&shared.id.0));
    assert_eq!(claim_count(&holders, center), 1);
    holders.finish_stage_generation(first)?;
    assert_eq!(claim_count(&holders, center), 0);
    Ok(())
}

#[test]
fn repromoted_shared_future_retains_its_new_task_until_late_completion() -> Result<()> {
    let (mut holders, identity, center) = single_holder(33)?;
    holders.request_generation_stage(center, GenerationStage::Empty)?;
    let Some(GenerationRequest::Stage(first)) = holders.next_generation_work() else {
        anyhow::bail!("first task missing")
    };
    let Some(GenerationStep::Started(started)) =
        holders.begin_claimed_generation_stage(&first, center, GenerationStage::Empty)?
    else {
        anyhow::bail!("first stage did not start")
    };
    holders.request_generation_stage(center, GenerationStage::StructureStarts)?;
    let Some(GenerationRequest::Stage(second)) = holders.next_generation_work() else {
        anyhow::bail!("second task missing")
    };
    let Some(GenerationStep::Existing(old)) =
        holders.begin_claimed_generation_stage(&second, center, GenerationStage::Empty)?
    else {
        anyhow::bail!("old future was not shared")
    };
    change_level(&mut holders, identity, center, 33, unloaded_level())?;
    assert!(!holders.generation_waits.contains_key(&old.id.0));
    holders.finish_stage_generation(second)?;
    change_level(&mut holders, identity, center, unloaded_level(), 33)?;
    let replacement = holders
        .request_generation_stage(center, GenerationStage::Empty)?
        .context("replacement future missing")?;
    assert_ne!(old.id, replacement.id);
    let Some(GenerationRequest::Stage(third)) = holders.next_generation_work() else {
        anyhow::bail!("replacement task missing")
    };
    let Some(GenerationStep::Existing(waiting)) =
        holders.begin_claimed_generation_stage(&third, center, GenerationStage::Empty)?
    else {
        anyhow::bail!("replacement future was not shared")
    };
    assert_eq!(waiting.id, replacement.id);
    holders.finish_stage_generation(third)?;
    assert!(holders.generation_waits.contains_key(&replacement.id.0));
    assert_eq!(claim_count(&holders, center), 2);
    holders.finish_generation_stage(&started, GenerationFutureResult::ProtoChunk)?;
    assert!(!holders.generation_waits.contains_key(&replacement.id.0));
    assert_eq!(claim_count(&holders, center), 1);
    holders.finish_stage_generation(first)?;
    assert_eq!(claim_count(&holders, center), 0);
    Ok(())
}

#[test]
fn claimed_stage_rejects_foreign_and_outside_holders() -> Result<()> {
    let (mut holders, _, center) = single_holder(33)?;
    holders.request_generation_stage(center, GenerationStage::Empty)?;
    let Some(GenerationRequest::Stage(task)) = holders.next_generation_work() else {
        anyhow::bail!("task missing")
    };
    let outside = ChunkPos { x: 1, z: 0 };
    assert!(
        holders
            .begin_claimed_generation_stage(&task, outside, GenerationStage::Empty)
            .is_err()
    );
    let (mut foreign, _, _) = single_holder(33)?;
    assert!(
        foreign
            .begin_claimed_generation_stage(&task, center, GenerationStage::Empty)
            .is_err()
    );
    assert_eq!(holders.holders[&outside].started_stages, 0);
    holders.finish_stage_generation(task)?;
    Ok(())
}
