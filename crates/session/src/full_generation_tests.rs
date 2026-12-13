use std::collections::BTreeMap;

use anyhow::{Context, Result};
use native_world::loaded::ChunkPos;

use super::*;
use crate::ticking_preparation::{
    TickingFutureState, TickingPreparations, TickingRequestId, ticking_dependencies,
};

trait UpdateFullOnly {
    fn update_full_only(&mut self, level: i32) -> Option<(FullFutureId, FullFutureResult)>;
}

impl UpdateFullOnly for FullGenerationHolder {
    fn update_full_only(&mut self, level: i32) -> Option<(FullFutureId, FullFutureResult)> {
        let mut completion = None;
        self.update_highest_allowed_status(level, |event| {
            assert_eq!(event.stage, GenerationStage::Full);
            completion = Some((FullFutureId(event.id.0), FullFutureResult::Unavailable));
        });
        completion
    }
}

fn state(future: FullFuture) -> &'static str {
    match future.result {
        None => "waiting",
        Some(FullFutureResult::Full) => "full",
        Some(FullFutureResult::Unavailable) => "unavailable",
        Some(FullFutureResult::Exceptional) => "exception",
    }
}

fn completed(
    expected: FullFutureId,
    event: Option<(FullFutureId, FullFutureResult)>,
) -> Result<FullFuture> {
    let (id, result) = event.context("expected a FULL completion")?;
    anyhow::ensure!(id == expected, "the wrong FULL future completed");
    Ok(FullFuture {
        id,
        result: Some(result),
    })
}

fn lifecycle_trace() -> Result<Vec<String>> {
    let mut ids = FullFutureIds::default();
    let mut holder = FullGenerationHolder::default();
    let owner = holder.owner();
    let initial = holder.request_full(&mut ids)?;
    assert!(holder.update_full_only(32).is_none());
    let first = holder.request_full(&mut ids)?;
    let again = holder.request_full(&mut ids)?;
    // A ticket change alone does not apply the highest-status pass.
    let before_demotion = holder.request_full(&mut ids)?;
    let first_cancelled = completed(first.id, holder.update_full_only(34))?;
    let unloaded = holder.request_full(&mut ids)?;
    let before_promotion = holder.request_full(&mut ids)?;
    assert!(holder.update_full_only(33).is_none());
    let second = holder.request_full(&mut ids)?;
    let second_before_completion = state(second);
    let second_completed = completed(second.id, holder.complete_full(&owner, &mut ids)?)?;
    let current = holder.request_full(&mut ids)?;
    assert!(holder.update_full_only(34).is_none());
    let hidden = holder.request_full(&mut ids)?;
    assert!(holder.update_full_only(31).is_none());
    let restored = holder.request_full(&mut ids)?;
    let duplicate_rejected = holder.complete_full(&owner, &mut ids).is_err();

    let mut late = FullGenerationHolder::default();
    let late_owner = late.owner();
    late.update_full_only(32);
    let late_old = late.request_full(&mut ids)?;
    let late_cancelled = completed(late_old.id, late.update_full_only(34))?;
    assert!(late.complete_full(&late_owner, &mut ids)?.is_none());
    let late_hidden = late.request_full(&mut ids)?;
    late.update_full_only(33);
    let late_restored = late.request_full(&mut ids)?;

    let mut replaced = FullGenerationHolder::default();
    let replaced_owner = replaced.owner();
    replaced.update_full_only(32);
    let replaced_old = replaced.request_full(&mut ids)?;
    let replaced_cancelled = completed(replaced_old.id, replaced.update_full_only(34))?;
    replaced.update_full_only(33);
    let replaced_new = replaced.request_full(&mut ids)?;
    let replaced_done = completed(
        replaced_new.id,
        replaced.complete_full(&replaced_owner, &mut ids)?,
    )?;

    let mut extreme = FullGenerationHolder::default();
    extreme.update_full_only(i32::MIN);
    let extreme = extreme.request_full(&mut ids)?;
    Ok(vec![
        format!("initial|{}", state(initial)),
        format!(
            "pending-reused|{}|{}",
            first.id == again.id,
            first.id == before_demotion.id
        ),
        format!(
            "demoted|{}|{}|{}",
            state(first_cancelled),
            state(unloaded),
            initial.id == unloaded.id
        ),
        format!("before-promotion|{}", before_promotion.id == unloaded.id),
        format!(
            "new-future|{}|{}",
            second.id != first.id,
            second_before_completion
        ),
        format!(
            "completed-reused|{}|{}|{}",
            second_completed.id == current.id,
            hidden.id == unloaded.id,
            restored.id == second.id
        ),
        format!("duplicate-rejected|{duplicate_rejected}"),
        format!(
            "late-unloaded|{}|{}|{}",
            state(late_cancelled),
            late_hidden.id == unloaded.id,
            state(late_restored)
        ),
        format!(
            "late-replacement|{}|{}|{}",
            state(replaced_cancelled),
            replaced_old.id != replaced_new.id,
            state(replaced_done)
        ),
        format!("overflow-level|{}", state(extreme)),
    ])
}

#[test]
fn cancelled_full_dependency_does_not_activate_an_old_ticking_request() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let positions = ticking_dependencies(center);
    let mut ids = FullFutureIds::default();
    let mut holders = BTreeMap::new();
    let mut futures = BTreeMap::new();
    for position in positions {
        let mut holder = FullGenerationHolder::default();
        holder.update_full_only(33);
        futures.insert(position, holder.request_full(&mut ids)?);
        holders.insert(position, holder);
    }
    let mut queue = TickingPreparations::default();
    let first = TickingRequestId(1);
    queue.start(first, center, |position| futures.get(&position).copied())?;
    for position in positions.iter().take(8) {
        let holder = holders.get_mut(position).unwrap();
        let owner = holder.owner();
        let (id, result) = holder
            .complete_full(&owner, &mut ids)?
            .context("pending generation future")?;
        queue.complete(id, result)?;
    }
    assert_eq!(queue.queued_len(), 0);

    let last = holders.get_mut(&positions[8]).unwrap();
    let old_owner = last.owner();
    let (id, result) = last
        .update_full_only(34)
        .context("pending FULL cancellation")?;
    queue.complete(id, result)?;
    queue.dispatch_next(|callback| {
        callback.dispatch(
            |_| anyhow::bail!("cancelled request postprocessed"),
            |_| anyhow::bail!("cancelled request unpacked"),
            |_| anyhow::bail!("cancelled request activated"),
        )
    })?;
    assert_eq!(queue.state(first), Some(TickingFutureState::Unavailable));

    // A validated late result belongs to the same holder, but cannot turn
    // its already-cancelled ticking request into a successful one.
    assert!(last.complete_full(&old_owner, &mut ids)?.is_none());
    last.update_full_only(33);
    for (position, holder) in &mut holders {
        futures.insert(*position, holder.request_full(&mut ids)?);
    }
    let second = TickingRequestId(2);
    queue.start(second, center, |position| futures.get(&position).copied())?;
    queue.dispatch_next(|callback| callback.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(())))?;
    assert_eq!(queue.state(first), Some(TickingFutureState::Unavailable));
    assert_eq!(queue.state(second), Some(TickingFutureState::Available));
    Ok(())
}

#[test]
fn generation_results_are_bound_to_the_original_holder() -> Result<()> {
    let mut ids = FullFutureIds::default();
    let original = FullGenerationHolder::default();
    let old_owner = original.owner();
    let mut replacement = FullGenerationHolder::default();
    replacement.update_full_only(33);
    let pending = replacement.request_full(&mut ids)?;
    assert!(replacement.complete_full(&old_owner, &mut ids).is_err());
    assert_eq!(replacement.request_full(&mut ids)?, pending);
    let owner = replacement.owner();
    assert_eq!(
        replacement.complete_full(&owner, &mut ids)?,
        Some((pending.id, FullFutureResult::Full))
    );
    Ok(())
}

fn stage_state(future: GenerationFuture) -> &'static str {
    match future.result {
        None => "waiting",
        Some(GenerationFutureResult::Unavailable) => "unavailable",
        Some(GenerationFutureResult::Exceptional) => "exception",
        Some(GenerationFutureResult::ProtoChunk) => "proto",
        Some(GenerationFutureResult::ImposterProtoChunk) => "imposter",
        Some(GenerationFutureResult::LevelChunk) => "level",
        Some(GenerationFutureResult::OtherChunk) => "other",
    }
}

fn stage_lifecycle_trace() -> Result<Vec<String>> {
    use GenerationFutureResult::{ProtoChunk, Unavailable};
    use GenerationStage::{Empty, Full, InitializeLight};

    let mut ids = FullFutureIds::default();
    let mut output = Vec::new();
    for ticket in [i32::MIN, 30, 33, 34, 35, 36, 45, 46, i32::MAX] {
        let mut holder = FullGenerationHolder::default();
        holder.update_highest_allowed_status(ticket, |_| unreachable!());
        let mut states = Vec::new();
        for stage in GenerationStage::ALL {
            states.push(stage_state(holder.request_stage(stage, &mut ids)?));
        }
        output.push(format!("levels|{ticket}|{}", states.join(",")));
    }

    for from in [32, 33, 34, 35, 36, 43, 44, 45] {
        for to in [32, 33, 34, 35, 36, 43, 44, 45] {
            let mut holder = FullGenerationHolder::default();
            holder.update_highest_allowed_status(from, |_| unreachable!());
            let mut before = GenerationStage::ALL
                .into_iter()
                .map(|stage| holder.request_stage(stage, &mut ids))
                .collect::<Result<Vec<_>>>()?;
            let mut cancellations = Vec::new();
            holder.update_highest_allowed_status(to, |event| {
                let future = &mut before[event.stage as usize];
                assert_eq!(future.id, event.id);
                future.result = Some(event.result);
                cancellations.push(event.stage.id());
            });
            let old_states = before.into_iter().map(stage_state).collect::<Vec<_>>();
            let new_states = GenerationStage::ALL
                .into_iter()
                .map(|stage| holder.request_stage(stage, &mut ids).map(stage_state))
                .collect::<Result<Vec<_>>>()?;
            output.push(format!(
                "transition|{from}|{to}|{}|{}|{}",
                cancellations.join(","),
                old_states.join(","),
                new_states.join(",")
            ));
        }
    }

    let mut both = FullGenerationHolder::default();
    both.update_highest_allowed_status(33, |_| unreachable!());
    let mut light = both.request_stage(InitializeLight, &mut ids)?;
    let mut full = both.request_stage(Full, &mut ids)?;
    let mut events = Vec::new();
    both.update_highest_allowed_status(35, |event| match event.stage {
        InitializeLight => {
            assert_eq!(event.id, light.id);
            light.result = Some(event.result);
            events.push(format!("light:{}", stage_state(full)));
        }
        Full => {
            assert_eq!(event.id, full.id);
            full.result = Some(event.result);
            events.push(format!("full:{}", stage_state(light)));
        }
        _ => panic!("unexpected demoted future"),
    });
    output.push(format!(
        "demote|{}|{}|{}|{}",
        events.join(","),
        stage_state(light),
        stage_state(full),
        both.request_stage(InitializeLight, &mut ids)?.id == both.request_stage(Full, &mut ids)?.id
    ));

    let mut partial = FullGenerationHolder::default();
    partial.update_highest_allowed_status(33, |_| unreachable!());
    let mut partial_light = partial.request_stage(InitializeLight, &mut ids)?;
    let mut partial_full = partial.request_stage(Full, &mut ids)?;
    partial.update_highest_allowed_status(34, |event| {
        assert_eq!(event.id, partial_full.id);
        partial_full.result = Some(event.result);
    });
    output.push(format!(
        "partial|{}|{}|{}",
        stage_state(partial_light),
        stage_state(partial_full),
        partial_light.id == partial.request_stage(InitializeLight, &mut ids)?.id
    ));
    partial.update_highest_allowed_status(35, |event| {
        assert_eq!(event.id, partial_light.id);
        partial_light.result = Some(event.result);
    });
    output.push(format!("partial-next|{}", stage_state(partial_light)));

    let mut ready = FullGenerationHolder::default();
    let owner = ready.owner();
    ready.update_highest_allowed_status(34, |_| unreachable!());
    let mut ready_future = ready.request_stage(InitializeLight, &mut ids)?;
    let result = ready
        .complete_stage(&owner, &mut ids, InitializeLight, ProtoChunk)?
        .unwrap();
    assert_eq!(result.id, ready_future.id);
    ready_future.result = Some(result.result);
    ready.update_highest_allowed_status(35, |_| unreachable!());
    let hidden = ready.request_stage(InitializeLight, &mut ids)?;
    ready.update_highest_allowed_status(34, |_| unreachable!());
    let restored = ready.request_stage(InitializeLight, &mut ids)?;
    let duplicate_rejected = ready
        .complete_stage(&owner, &mut ids, InitializeLight, ProtoChunk)
        .is_err();
    output.push(format!(
        "completed|{}|{}|{}|{}",
        stage_state(ready_future),
        stage_state(hidden),
        ready_future.id == restored.id,
        duplicate_rejected
    ));

    let mut late = FullGenerationHolder::default();
    let owner = late.owner();
    late.update_highest_allowed_status(34, |_| unreachable!());
    let mut previous = late.request_stage(InitializeLight, &mut ids)?;
    late.update_highest_allowed_status(35, |event| previous.result = Some(event.result));
    late.update_highest_allowed_status(34, |_| unreachable!());
    let mut current = late.request_stage(InitializeLight, &mut ids)?;
    let result = late
        .complete_stage(&owner, &mut ids, InitializeLight, ProtoChunk)?
        .unwrap();
    assert_eq!(result.id, current.id);
    current.result = Some(result.result);
    output.push(format!(
        "late|{}|{}|{}",
        stage_state(previous),
        previous.id != current.id,
        stage_state(current)
    ));

    let mut converted = FullGenerationHolder::default();
    let owner = converted.owner();
    converted.update_highest_allowed_status(33, |_| unreachable!());
    for stage in GenerationStage::ALL
        .into_iter()
        .filter(|&stage| stage != Full)
    {
        assert!(
            converted
                .complete_stage(&owner, &mut ids, stage, ProtoChunk)?
                .is_none()
        );
    }
    let old_light = converted.request_stage(InitializeLight, &mut ids)?;
    let old_empty = converted.request_stage(Empty, &mut ids)?;
    let old_full = converted.request_stage(Full, &mut ids)?;
    converted.replace_proto_chunks(&owner, &mut ids)?;
    let new_light = converted.request_stage(InitializeLight, &mut ids)?;
    let new_empty = converted.request_stage(Empty, &mut ids)?;
    output.push(format!(
        "replace|{}|{}|{}|{}|{}|{}",
        stage_state(old_light),
        stage_state(new_light),
        old_light.id != new_light.id,
        new_light.id == new_empty.id,
        old_empty.id != new_empty.id,
        old_full.id == converted.request_stage(Full, &mut ids)?.id
    ));

    let foreign = FullGenerationHolder::default().owner();
    assert!(
        converted
            .complete_stage(&foreign, &mut ids, Full, GenerationFutureResult::LevelChunk)
            .is_err()
    );
    assert!(
        converted
            .complete_stage(&owner, &mut ids, Full, Unavailable)
            .is_err()
    );
    assert!(
        converted
            .complete_stage(&owner, &mut ids, Full, ProtoChunk)
            .is_err()
    );
    Ok(output)
}

#[test]
fn stage_futures_preserve_holder_identity_and_completion_order() -> Result<()> {
    let trace = stage_lifecycle_trace()?;
    assert!(
        trace.iter().any(
            |line| line == "demote|light:waiting,full:unavailable|unavailable|unavailable|true"
        )
    );
    assert!(
        trace
            .iter()
            .any(|line| line == "replace|proto|imposter|true|true|true|true")
    );
    Ok(())
}

#[test]
fn incomplete_conversion_leaves_completed_stage_futures_unchanged() -> Result<()> {
    let mut holder = FullGenerationHolder::default();
    let mut ids = FullFutureIds::default();
    let owner = holder.owner();
    holder.update_highest_allowed_status(33, |_| unreachable!());
    for stage in GenerationStage::ALL
        .into_iter()
        .filter(|&stage| stage != GenerationStage::Spawn && stage != GenerationStage::Full)
    {
        holder.complete_stage(&owner, &mut ids, stage, GenerationFutureResult::ProtoChunk)?;
    }
    let empty = holder.request_stage(GenerationStage::Empty, &mut ids)?;
    assert!(holder.replace_proto_chunks(&owner, &mut ids).is_err());
    let unchanged = holder.request_stage(GenerationStage::Empty, &mut ids)?;
    assert_eq!(unchanged.id, empty.id);
    assert_eq!(unchanged.result, Some(GenerationFutureResult::ProtoChunk));

    holder.complete_stage(
        &owner,
        &mut ids,
        GenerationStage::Spawn,
        GenerationFutureResult::ProtoChunk,
    )?;
    holder.replace_proto_chunks(&owner, &mut ids)?;
    let replaced = holder.request_stage(GenerationStage::Empty, &mut ids)?;
    assert_ne!(replaced.id, empty.id);
    assert_eq!(
        replaced.result,
        Some(GenerationFutureResult::ImposterProtoChunk)
    );
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn generation_stage_holder_matches_java_26_3() -> Result<()> {
    let expected = crate::worldgen::postprocessing_java_results(
        "GenerationStageHolderOracle",
        include_str!("../tests/java/GenerationStageHolderOracle.java"),
        &[],
    );
    assert_eq!(stage_lifecycle_trace()?, expected);
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn full_generation_holder_matches_java_26_3() -> Result<()> {
    let expected = crate::worldgen::postprocessing_java_results(
        "FullGenerationHolderOracle",
        include_str!("../tests/java/FullGenerationHolderOracle.java"),
        &[],
    );
    assert_eq!(lifecycle_trace()?, expected);
    Ok(())
}
