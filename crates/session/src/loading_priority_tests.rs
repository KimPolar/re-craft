use super::*;
use native_world::generation_light::{ChunkDispatchStep, LightQueueTask};

fn change<T>(
    holders: &mut LoadingHolders,
    dispatchers: &mut HolderTaskDispatchers<T>,
    position: ChunkPos,
    previous: u8,
    level: u8,
) -> Result<HolderIdentity> {
    let holder = holders
        .schedule(LoadingLevelChange {
            position,
            previous,
            level,
        })?
        .context("changed holder missing")?;
    holders.update_highest_allowed_status(holder)?;
    let mut notify = |_: ChunkPos, _: FullChunkStatus| -> Result<()> {
        anyhow::bail!("test holder unexpectedly changed visibility")
    };
    holders
        .status_driver_with_priorities(&mut notify, dispatchers)?
        .update_futures(holder)?;
    Ok(holder)
}

fn drain_generation(
    holders: &LoadingHolders,
    dispatchers: &mut HolderTaskDispatchers<u64>,
) -> Result<Vec<u64>> {
    let mut order = Vec::new();
    while let Some(step) = dispatchers.step_generation(holders)? {
        match step {
            ChunkDispatchStep::Dispatched {
                tasks, schedule, ..
            } => {
                for task in tasks {
                    order.push(task.task);
                    dispatchers.complete_generation(task.receipt)?;
                }
                dispatchers.finish_generation_scheduling(schedule)?;
            }
            ChunkDispatchStep::Released { .. } => anyhow::bail!("unexpected release"),
            _ => {}
        }
    }
    Ok(order)
}

fn drain_light(
    holders: &LoadingHolders,
    dispatchers: &mut HolderTaskDispatchers<u64>,
) -> Result<Vec<u64>> {
    let mut order = Vec::new();
    while let Some(step) = dispatchers.step_light(holders)? {
        match step {
            ChunkDispatchStep::Dispatched {
                tasks, schedule, ..
            } => {
                for task in tasks {
                    let LightQueueTask::PostNotify { completion } = task.task else {
                        anyhow::bail!("unexpected light task")
                    };
                    order.push(completion);
                    dispatchers.complete_light(task.receipt)?;
                }
                dispatchers.finish_light_scheduling(schedule)?;
            }
            ChunkDispatchStep::Released { .. } => anyhow::bail!("unexpected release"),
            _ => {}
        }
    }
    Ok(order)
}

fn row(name: &str, values: &[u64]) -> String {
    format!(
        "{name}|{}",
        values
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn holder_priority_trace() -> Result<Vec<String>> {
    let a = ChunkPos { x: 0, z: 0 };
    let b = ChunkPos { x: 1, z: 0 };
    let unloaded = unloaded_level();
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::attach(&mut holders)?;
    let old = change(&mut holders, &mut dispatchers, a, unloaded, 37)?;
    let other = change(&mut holders, &mut dispatchers, b, unloaded, 40)?;
    let mut notify = |_: ChunkPos, _: FullChunkStatus| Ok(());
    assert!(holders.status_driver(&mut notify).is_err());
    let mut rows = vec![format!(
        "initial|{}|{}|{}",
        holders.holder_queue_level(old)?,
        holders.holder_queue_level(other)?,
        holders.visible_queue_level(a)?
    )];
    dispatchers.submit_generation(&holders, old, 1)?;
    dispatchers.submit_generation(&holders, other, 2)?;
    dispatchers.submit_light(&holders, a, LightQueueTask::PostNotify { completion: 11 })?;
    dispatchers.submit_light_fixed(
        &holders,
        b,
        38,
        LightQueueTask::PostNotify { completion: 12 },
    )?;
    for _ in 0..2 {
        assert!(matches!(
            dispatchers.step_generation(&holders)?,
            Some(ChunkDispatchStep::Reprioritized)
        ));
        assert!(matches!(
            dispatchers.step_light(&holders)?,
            Some(ChunkDispatchStep::Reprioritized)
        ));
    }
    assert!(matches!(
        dispatchers.step_light(&holders)?,
        Some(ChunkDispatchStep::Submitted)
    ));
    rows.push(format!(
        "before_visible|{}|{}|{}",
        holders.holder_queue_level(old)?,
        holders.holder_queue_level(other)?,
        holders.visible_queue_level(a)?
    ));
    assert!(holders.promote_visible());
    rows.push(row(
        "generation",
        &drain_generation(&holders, &mut dispatchers)?,
    ));
    rows.push(row("light", &drain_light(&holders, &mut dispatchers)?));

    // The dispatchers share a queue level even when they process a change at
    // different times, so the second can observe the first dispatcher's write.
    dispatchers.submit_light(&holders, a, LightQueueTask::PostNotify { completion: 16 })?;
    assert!(matches!(
        dispatchers.step_light(&holders)?,
        Some(ChunkDispatchStep::Submitted)
    ));
    change(&mut holders, &mut dispatchers, a, 37, 40)?;
    assert!(matches!(
        dispatchers.step_generation(&holders)?,
        Some(ChunkDispatchStep::Reprioritized)
    ));
    assert!(matches!(
        dispatchers.step_light(&holders)?,
        Some(ChunkDispatchStep::Reprioritized)
    ));
    dispatchers.submit_light_fixed(
        &holders,
        b,
        38,
        LightQueueTask::PostNotify { completion: 17 },
    )?;
    rows.push(row(
        "shared_queue_race",
        &drain_light(&holders, &mut dispatchers)?,
    ));

    dispatchers.submit_generation(&holders, old, 3)?;
    change(&mut holders, &mut dispatchers, a, 40, unloaded)?;
    assert!(holders.retire_unloaded_holder(a)?);
    let replacement = change(&mut holders, &mut dispatchers, a, unloaded, 35)?;
    assert_ne!(old, replacement);
    dispatchers.submit_generation(&holders, replacement, 4)?;
    dispatchers.submit_light(&holders, a, LightQueueTask::PostNotify { completion: 13 })?;
    for _ in 0..2 {
        assert!(matches!(
            dispatchers.step_generation(&holders)?,
            Some(ChunkDispatchStep::Reprioritized)
        ));
        assert!(matches!(
            dispatchers.step_light(&holders)?,
            Some(ChunkDispatchStep::Reprioritized)
        ));
    }
    assert!(matches!(
        dispatchers.step_light(&holders)?,
        Some(ChunkDispatchStep::Submitted)
    ));
    rows.push(format!(
        "replaced|{}|{}",
        holders.visible_queue_level(a)?,
        holders.holder_queue_level(replacement)?
    ));
    assert!(holders.promote_visible());
    dispatchers.submit_light(&holders, a, LightQueueTask::PostNotify { completion: 14 })?;
    dispatchers.submit_light_fixed(
        &holders,
        b,
        38,
        LightQueueTask::PostNotify { completion: 15 },
    )?;
    rows.push(row(
        "generation_replaced",
        &drain_generation(&holders, &mut dispatchers)?,
    ));
    rows.push(row(
        "light_replaced",
        &drain_light(&holders, &mut dispatchers)?,
    ));
    Ok(rows)
}

#[test]
fn holder_priorities_follow_queue_delivery_and_visible_replacement() -> Result<()> {
    let unloaded = unloaded_level();
    assert_eq!(
        holder_priority_trace()?,
        [
            format!("initial|{unloaded}|{unloaded}|{unloaded}"),
            format!("before_visible|37|40|{unloaded}"),
            "generation|1,2".into(),
            "light|12,11".into(),
            "shared_queue_race|16,17".into(),
            format!("replaced|{unloaded}|35"),
            "generation_replaced|4,3".into(),
            "light_replaced|14,15,13".into(),
        ]
    );
    Ok(())
}

#[test]
fn dispatched_holder_generation_request_drains_after_demotion() -> Result<()> {
    let position = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::<GenerationRequest>::attach(&mut holders)?;
    let identity = change(
        &mut holders,
        &mut dispatchers,
        position,
        unloaded_level(),
        37,
    )?;
    assert!(
        holders
            .request_generation_stage(position, GenerationStage::Empty)?
            .is_some()
    );
    assert!(dispatchers.submit_next_generation(&mut holders)?);
    assert!(!dispatchers.submit_next_generation(&mut holders)?);
    change(
        &mut holders,
        &mut dispatchers,
        position,
        37,
        unloaded_level(),
    )?;
    assert!(holders.retire_unloaded_holder(position).is_err());
    let (request, receipt, schedule) = loop {
        match dispatchers.step_generation(&holders)? {
            Some(ChunkDispatchStep::Dispatched {
                mut tasks,
                schedule,
                ..
            }) => {
                assert_eq!(tasks.len(), 1);
                let task = tasks.pop().unwrap();
                break (task.task, task.receipt, schedule);
            }
            Some(_) => {}
            None => anyhow::bail!("generation task was not dispatched"),
        }
    };
    let GenerationRequest::Stage(request) = request else {
        anyhow::bail!("expected a staged generation request")
    };
    assert_eq!(request.position(), position);
    assert_eq!(request.target(), GenerationStage::Empty);
    assert!(request.is_cancelled());
    dispatchers.complete_generation(receipt)?;
    dispatchers.finish_generation_scheduling(schedule)?;
    holders.finish_stage_generation(request)?;
    assert!(holders.retire_unloaded_holder(position)?);
    assert!(holders.position(identity).is_err());
    Ok(())
}

#[test]
fn priority_dispatchers_are_bound_to_one_empty_coordinator() -> Result<()> {
    let mut first = LoadingHolders::new_with_status_tracking()?;
    let mut second = LoadingHolders::new_with_status_tracking()?;
    assert!(first.visible_queue_level(ChunkPos { x: 0, z: 0 }).is_err());
    let mut first_dispatchers = HolderTaskDispatchers::<u64>::attach(&mut first)?;
    let mut second_dispatchers = HolderTaskDispatchers::<u64>::attach(&mut second)?;
    let position = ChunkPos { x: 0, z: 0 };
    let identity = change(
        &mut first,
        &mut first_dispatchers,
        position,
        unloaded_level(),
        37,
    )?;
    assert!(HolderTaskDispatchers::<u64>::attach(&mut first).is_err());
    assert!(
        second_dispatchers
            .submit_generation(&first, identity, 1)
            .is_err()
    );
    let mut notify = |_: ChunkPos, _: FullChunkStatus| Ok(());
    assert!(
        first
            .status_driver_with_priorities(&mut notify, &mut second_dispatchers)
            .is_err()
    );
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn holder_priorities_match_java_dispatchers() -> Result<()> {
    let java = crate::worldgen::postprocessing_java_results(
        "HolderPriorityDispatcherOracle",
        include_str!("../tests/java/HolderPriorityDispatcherOracle.java"),
        &[],
    );
    assert_eq!(holder_priority_trace()?, java);
    Ok(())
}
