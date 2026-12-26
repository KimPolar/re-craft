use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};

use super::*;
use crate::{
    distance_updates::DistanceUpdates,
    simulation_player::{PlayerLoadingTicketChange, PlayerSection},
    simulation_tickets::SimulationTickets,
};

fn pump_player(player: &mut PlayerSimulation, changes: &mut Vec<PlayerLoadingTicketChange>) {
    for _ in 0..100 {
        while player.step_player_loading_dispatcher() {}
        if !player.step_player_loading_main(|change| changes.push(change)) {
            break;
        }
    }
    while player.step_player_loading_dispatcher() {}
}

fn dispatch_events(holders: &mut LoadingHolders, player: &mut PlayerSimulation) -> Result<()> {
    while let Some(event) = holders.peek_executor_event() {
        assert_eq!(holders.next_executor_event(), Some(event));
        match event {
            TickingExecutorEvent::StructureLoad(_) => {
                anyhow::bail!("unexpected structure callback")
            }
            TickingExecutorEvent::AccessibleStatus(_) => {
                anyhow::bail!("unexpected accessible callback")
            }
            TickingExecutorEvent::BlockQueued(expected) => {
                let (actual, consumed) = holders
                    .preparations_mut()
                    .dispatch_next(|callback| {
                        callback.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(()))
                    })?
                    .context("block event has no matching callback")?;
                ensure!(
                    actual == expected && consumed,
                    "block callback order changed"
                );
            }
            TickingExecutorEvent::EntityListener { listener, state } => {
                holders.deliver_entity_event(player, listener, state)?;
            }
        }
    }
    holders.reap_retired();
    Ok(())
}

#[test]
fn player_loading_waits_for_actual_full_completions() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut player = PlayerSimulation::new(SimulationTickets::with_loading_tracker(), 2);
    player.set_loading_view_distance(2);
    player.observe_player(PlayerSection { x: 0, y: 0, z: 0 }, false, true);
    player.run_updates();
    let mut changes = Vec::new();
    pump_player(&mut player, &mut changes);
    assert_eq!(changes.len(), 4);

    let mut updates = DistanceUpdates::default();
    let mut holders = LoadingHolders::new()?;
    assert!(updates.run(&mut player, &mut holders)?);
    assert!(!updates.run(&mut player, &mut holders)?);
    assert_eq!(holders.block_state(center)?, TickingFutureState::Waiting);
    assert_eq!(holders.entity_state(center)?, TickingFutureState::Waiting);
    let (initial_blocks, initial_entities) = holders.ticking_ready_positions()?;
    assert!(!initial_blocks.contains(&center));
    assert!(!initial_entities.contains(&center));
    let (same_blocks, same_entities) = holders.ticking_ready_positions()?;
    assert!(Arc::ptr_eq(&initial_blocks, &same_blocks));
    assert!(Arc::ptr_eq(&initial_entities, &same_entities));

    let mut requested = BTreeMap::new();
    while let Some(request) = holders.next_generation_request() {
        let position = request.position();
        assert!(requested.insert(position, request).is_none());
    }
    let neighbors = entity_ticking_dependencies(center);
    for &position in neighbors.iter().take(24) {
        holders.complete_full_generation(
            requested
                .remove(&position)
                .context("entity neighbor was not requested")?,
        )?;
    }
    assert_eq!(holders.entity_state(center)?, TickingFutureState::Waiting);
    pump_player(&mut player, &mut changes);
    assert_eq!(changes.len(), 4);
    let last = requested
        .remove(&neighbors[24])
        .context("last entity neighbor was not requested")?;
    holders.defer_generation_request(last)?;
    let retry = holders
        .next_generation_request()
        .context("deferred generation request was lost")?;
    assert_eq!(retry.position(), neighbors[24]);
    holders.complete_full_generation(retry)?;
    assert_eq!(holders.entity_state(center)?, TickingFutureState::Available);
    // FULL completion only queues the block callback; it does not execute it.
    assert_eq!(holders.block_state(center)?, TickingFutureState::Waiting);
    let (blocks, entities) = holders.ticking_ready_positions()?;
    assert!(!blocks.contains(&center));
    assert!(entities.contains(&center));
    assert!(Arc::ptr_eq(&blocks, &initial_blocks));
    assert!(!Arc::ptr_eq(&entities, &initial_entities));
    dispatch_events(&mut holders, &mut player)?;
    assert_eq!(holders.block_state(center)?, TickingFutureState::Available);
    let (blocks, entities_again) = holders.ticking_ready_positions()?;
    assert!(blocks.contains(&center));
    assert!(Arc::ptr_eq(&entities, &entities_again));
    pump_player(&mut player, &mut changes);
    assert!(changes.len() > 4);
    Ok(())
}

#[test]
fn unloaded_holder_waits_for_old_work_and_rejects_stale_completion() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new()?;
    let mut identities = BTreeMap::new();
    for position in ticking_dependencies(center) {
        let level = if position == center { 32 } else { 33 };
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level,
            })?
            .context("holder was not created")?;
        identities.insert(position, identity);
    }
    for &identity in identities.values() {
        holders.update_highest_allowed_status(identity)?;
    }
    let original = identities[&center];
    holders.update_futures(original)?;
    let request = loop {
        let request = holders
            .next_generation_request()
            .context("center generation request missing")?;
        if request.position() == center {
            break request;
        }
    };
    let stale = FullGenerationRequest {
        position: request.position,
        owner: request.owner.clone(),
        task: request.task,
        read_permit: request.read_permit.clone(),
    };
    holders.schedule(LoadingLevelChange {
        position: center,
        previous: 32,
        level: unloaded_level(),
    })?;
    holders.update_highest_allowed_status(original)?;
    holders.update_futures(original)?;
    assert!(holders.retire_unloaded_holder(center).is_err());
    holders.discard_unneeded_generation_request(request)?;
    assert!(holders.retire_unloaded_holder(center)?);
    assert_eq!(holders.preparations_mut().tracked_full_future_count(), 0);
    assert_eq!(
        holders.block_state(center)?,
        TickingFutureState::Unavailable
    );

    let replacement = holders
        .schedule(LoadingLevelChange {
            position: center,
            previous: unloaded_level(),
            level: 32,
        })?
        .context("replacement holder was not created")?;
    assert_ne!(original.id, replacement.id);
    holders.update_highest_allowed_status(replacement)?;
    holders.update_futures(replacement)?;
    let current = loop {
        let request = holders
            .next_generation_request()
            .context("replacement generation request missing")?;
        if request.position() == center {
            break request;
        }
    };
    assert!(holders.complete_full_generation(stale).is_err());
    assert!(holders.complete_full_generation(current)?);
    assert_eq!(holders.block_state(center)?, TickingFutureState::Waiting);
    Ok(())
}

fn full_generation_fixture() -> Result<(LoadingHolders, HolderIdentity, ChunkPos)> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new()?;
    let mut identities = BTreeMap::new();
    for position in ticking_dependencies(center) {
        let level = if position == center { 32 } else { 33 };
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level,
            })?
            .context("holder was not created")?;
        identities.insert(position, identity);
    }
    for &identity in identities.values() {
        holders.update_highest_allowed_status(identity)?;
    }
    let center_holder = identities[&center];
    holders.update_futures(center_holder)?;
    Ok((holders, center_holder, center))
}

fn take_generation_at(
    holders: &mut LoadingHolders,
    center: ChunkPos,
) -> Result<FullGenerationRequest> {
    let mut other = Vec::new();
    let requested = loop {
        let request = holders
            .next_generation_request()
            .context("generation request missing")?;
        if request.position() == center {
            break request;
        }
        other.push(request);
    };
    for request in other {
        holders.defer_generation_request(request)?;
    }
    Ok(requested)
}

fn set_holder_level(
    holders: &mut LoadingHolders,
    holder: HolderIdentity,
    position: ChunkPos,
    previous: u8,
    level: u8,
) -> Result<()> {
    assert_eq!(
        holders.schedule(LoadingLevelChange {
            position,
            previous,
            level
        })?,
        Some(holder)
    );
    holders.update_highest_allowed_status(holder)?;
    holders.update_futures(holder)?;
    Ok(())
}

fn restarted_generation_trace() -> Result<String> {
    let (mut holders, holder, center) = full_generation_fixture()?;
    let old = take_generation_at(&mut holders, center)?;
    let old_permit = old.read_permit();
    assert!(old_permit.is_active());
    set_holder_level(&mut holders, holder, center, 32, 34)?;
    assert!(!holders.generation_request_needed(&old)?);
    assert!(!old_permit.is_active());
    set_holder_level(&mut holders, holder, center, 34, 32)?;
    let current = take_generation_at(&mut holders, center)?;
    let current_permit = current.read_permit();
    assert!(!old_permit.is_active());
    assert!(current_permit.is_active());
    let trace = format!(
        "restart|{}|{}|{}|{}",
        !holders.generation_request_needed(&old)?,
        old.task != current.task,
        holders.generation_request_needed(&current)?,
        holders.holders[&center]
            .generation_task
            .as_ref()
            .is_some_and(|task| task.id == current.task)
    );
    assert!(!holders.complete_full_generation(old)?);
    assert!(holders.retired_generation_tasks.is_empty());
    assert!(holders.generation_request_needed(&current)?);
    assert!(holders.complete_full_generation(current)?);
    assert!(!current_permit.is_active());
    assert_eq!(holders.full_result(center), Some(FullFutureResult::Full));
    Ok(trace)
}

#[test]
fn cancelled_full_read_does_not_revive_after_holder_repromotion() -> Result<()> {
    assert_eq!(restarted_generation_trace()?, "restart|true|true|true|true");
    let (mut holders, holder, center) = full_generation_fixture()?;
    let old = take_generation_at(&mut holders, center)?;
    let permit = old.read_permit();
    holders.defer_generation_request(old)?;
    assert!(permit.is_active());
    let old = take_generation_at(&mut holders, center)?;
    assert!(permit.is_active());
    set_holder_level(&mut holders, holder, center, 32, 34)?;
    set_holder_level(&mut holders, holder, center, 34, 32)?;
    assert!(!permit.is_active());
    holders.defer_generation_request(old)?;
    assert!(holders.retired_generation_tasks.is_empty());
    let current = take_generation_at(&mut holders, center)?;
    assert!(holders.generation_request_needed(&current)?);

    let (mut holders, holder, center) = full_generation_fixture()?;
    let old_task = holders.holders[&center]
        .generation_task
        .as_ref()
        .context("queued task missing")?
        .id;
    let queued_permit = holders
        .requests
        .iter()
        .find_map(|request| match request {
            GenerationRequest::Full(request) if request.task == old_task => Some(request),
            _ => None,
        })
        .context("queued request missing")?
        .read_permit();
    assert!(queued_permit.is_active());
    set_holder_level(&mut holders, holder, center, 32, 34)?;
    assert!(!queued_permit.is_active());
    set_holder_level(&mut holders, holder, center, 34, 32)?;
    let current = take_generation_at(&mut holders, center)?;
    assert_ne!(current.task, old_task);
    assert!(holders.generation_request_needed(&current)?);

    let (mut holders, holder, center) = full_generation_fixture()?;
    let first = take_generation_at(&mut holders, center)?;
    set_holder_level(&mut holders, holder, center, 32, 34)?;
    set_holder_level(&mut holders, holder, center, 34, 32)?;
    let second = take_generation_at(&mut holders, center)?;
    set_holder_level(&mut holders, holder, center, 32, 34)?;
    set_holder_level(&mut holders, holder, center, 34, 32)?;
    let current = take_generation_at(&mut holders, center)?;
    assert!(!holders.generation_request_needed(&first)?);
    assert!(!holders.generation_request_needed(&second)?);
    assert_eq!(holders.retired_generation_tasks.len(), 2);
    holders.discard_unneeded_generation_request(second)?;
    holders.discard_unneeded_generation_request(first)?;
    assert!(holders.retired_generation_tasks.is_empty());
    assert!(holders.generation_request_needed(&current)?);

    let (mut holders, holder, center) = full_generation_fixture()?;
    let cancelled = take_generation_at(&mut holders, center)?;
    set_holder_level(&mut holders, holder, center, 32, unloaded_level())?;
    assert!(holders.retire_unloaded_holder(center).is_err());
    assert!(!holders.complete_full_generation(cancelled)?);
    assert!(holders.retire_unloaded_holder(center)?);

    let (mut holders, _, center) = full_generation_fixture()?;
    let request = take_generation_at(&mut holders, center)?;
    let permit = request.read_permit();
    assert!(permit.is_active());
    drop(holders);
    assert!(!permit.is_active());
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn restarted_full_generation_matches_java_task_replacement() -> Result<()> {
    let java = crate::worldgen::postprocessing_java_results(
        "GenerationTaskSchedulingOracle",
        include_str!("../tests/java/GenerationTaskSchedulingOracle.java"),
        &[],
    );
    let expected = java
        .iter()
        .find(|row| row.starts_with("restart|"))
        .context("Java restart result missing")?;
    assert_eq!(&restarted_generation_trace()?, expected);
    Ok(())
}
