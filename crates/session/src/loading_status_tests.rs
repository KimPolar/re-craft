use super::*;
use crate::{
    chunk_visibility::{EntityVisibility, FullChunkStatus},
    entity_sections::{EntityEventKind, EntityOrigin, EntitySections, NewEntity},
};
use native_world::loaded::BlockPosition;

#[derive(Default)]
struct Observed {
    sections: EntitySections<()>,
    statuses: Vec<(ChunkPos, FullChunkStatus)>,
    events: Vec<EntityEventKind>,
}

impl Observed {
    fn with_entity() -> Self {
        let mut observed = Self::default();
        assert!(observed.sections.add(
            NewEntity {
                id: 7,
                uuid: [0, 0, 0, 7],
                block_position: BlockPosition { x: 1, y: 8, z: 1 },
                always_ticking: false,
                origin: EntityOrigin::Loaded,
                value: (),
            },
            |event| observed.events.push(event.kind)
        ));
        observed
    }

    fn notify(&mut self, position: ChunkPos, status: FullChunkStatus) -> Result<()> {
        self.statuses.push((position, status));
        self.sections
            .set_chunk_visibility(position, status.visibility(), |event| {
                self.events.push(event.kind)
            })
            .map_err(|error| anyhow::anyhow!("entity section update failed: {error:?}"))
    }
}

fn fixture(center_level: u8) -> Result<(LoadingHolders, HolderIdentity)> {
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut center = None;
    for x in -15_i32..=15 {
        for z in -15_i32..=15 {
            let position = ChunkPos { x, z };
            let level = if position == (ChunkPos { x: 0, z: 0 }) {
                center_level
            } else if x.abs() <= 2 && z.abs() <= 2 {
                33
            } else {
                unloaded_level() - 1
            };
            let identity = holders
                .schedule(LoadingLevelChange {
                    position,
                    previous: unloaded_level(),
                    level,
                })?
                .context("fixture holder missing")?;
            holders.update_highest_allowed_status(identity)?;
            if position == (ChunkPos { x: 0, z: 0 }) {
                center = Some(identity);
            }
        }
    }
    Ok((holders, center.context("center holder missing")?))
}

fn update(
    holders: &mut LoadingHolders,
    identity: HolderIdentity,
    observed: &mut Observed,
) -> Result<()> {
    let mut notify = |position, status| observed.notify(position, status);
    holders.status_driver(&mut notify)?.update_futures(identity)
}

fn level(
    holders: &mut LoadingHolders,
    previous: u8,
    level: u8,
    observed: &mut Observed,
) -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let identity = holders
        .schedule(LoadingLevelChange {
            position: center,
            previous,
            level,
        })?
        .context("changed holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    update(holders, identity, observed)
}

fn finish_tasks(holders: &mut LoadingHolders) -> Result<usize> {
    let mut count = 0;
    while let Some(request) = holders.next_generation_work() {
        let (position, _, target) = request.identity();
        let GenerationRequest::Stage(request) = request else {
            anyhow::bail!("status-aware generation unexpectedly used the legacy FULL reader");
        };
        for stage in GenerationStage::ALL.into_iter().take(target as usize + 1) {
            let Some(GenerationStep::Started(started)) =
                holders.begin_generation_stage(position, stage)?
            else {
                anyhow::bail!("fixture stage was not started at {position:?} {stage:?}");
            };
            let result = if stage == GenerationStage::Full {
                GenerationFutureResult::LevelChunk
            } else {
                GenerationFutureResult::ProtoChunk
            };
            holders.finish_generation_stage(&started, result)?;
        }
        holders.finish_stage_generation(request)?;
        count += 1;
    }
    Ok(count)
}

fn drain(holders: &mut LoadingHolders, observed: &mut Observed) -> Result<()> {
    while let Some(event) = holders.peek_executor_event() {
        match event {
            TickingExecutorEvent::BlockQueued(expected) => {
                let (actual, consumed) = holders
                    .preparations_mut()
                    .dispatch_next(|callback| {
                        callback.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(()))
                    })?
                    .context("block callback missing")?;
                ensure!(actual == expected && consumed, "block callback differs");
                ensure!(
                    holders.next_executor_event() == Some(event),
                    "block event differs"
                );
            }
            TickingExecutorEvent::AccessibleStatus(_) => {
                let mut notify = |position, status| observed.notify(position, status);
                ensure!(
                    holders.dispatch_status_notification(&mut notify)?,
                    "status event was not delivered"
                );
            }
            _ => anyhow::bail!("unexpected executor event {event:?}"),
        }
    }
    Ok(())
}

#[test]
fn actual_holders_publish_statuses_at_their_future_and_demotion_boundaries() -> Result<()> {
    use EntityEventKind::*;
    let center = ChunkPos { x: 0, z: 0 };
    let (mut holders, identity) = fixture(31)?;
    let mut observed = Observed::with_entity();
    assert!(holders.update_futures(identity).is_err());
    update(&mut holders, identity, &mut observed)?;
    assert!(observed.statuses.is_empty());
    assert_eq!(
        observed.sections.chunk_visibility(center),
        EntityVisibility::Hidden
    );
    assert_eq!(finish_tasks(&mut holders)?, 25);
    assert!(observed.statuses.is_empty());
    drain(&mut holders, &mut observed)?;
    assert_eq!(
        observed.statuses,
        [(center, FullChunkStatus::EntityTicking)]
    );
    assert_eq!(observed.events, [TrackingStart, TickingStart]);

    level(&mut holders, 31, 32, &mut observed)?;
    level(&mut holders, 32, 33, &mut observed)?;
    level(&mut holders, 33, 34, &mut observed)?;
    assert_eq!(
        observed.statuses,
        [
            (center, FullChunkStatus::EntityTicking),
            (center, FullChunkStatus::BlockTicking),
            (center, FullChunkStatus::Full),
            (center, FullChunkStatus::Inaccessible),
        ]
    );
    assert_eq!(
        observed.events,
        [TrackingStart, TickingStart, TickingEnd, TrackingEnd]
    );
    assert_eq!(
        observed.sections.chunk_visibility(center),
        EntityVisibility::Hidden
    );
    holders.reap_retired();
    Ok(())
}

#[test]
fn queued_status_from_retired_holder_reaches_replacement_section_manager() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let (mut holders, identity) = fixture(33)?;
    let mut observed = Observed::with_entity();
    update(&mut holders, identity, &mut observed)?;
    assert_eq!(finish_tasks(&mut holders)?, 9);
    assert!(matches!(
        holders.peek_executor_event(),
        Some(TickingExecutorEvent::AccessibleStatus(_))
    ));
    level(&mut holders, 33, unloaded_level(), &mut observed)?;
    assert!(holders.retire_unloaded_holder(center)?);
    let replacement = holders
        .schedule(LoadingLevelChange {
            position: center,
            previous: unloaded_level(),
            level: 33,
        })?
        .context("replacement holder missing")?;
    holders.update_highest_allowed_status(replacement)?;
    assert_ne!(identity, replacement);
    drain(&mut holders, &mut observed)?;
    assert_eq!(
        observed.statuses,
        [
            (center, FullChunkStatus::Inaccessible),
            (center, FullChunkStatus::Full),
        ]
    );
    assert_eq!(
        observed.sections.chunk_visibility(center),
        EntityVisibility::Tracked
    );
    assert_eq!(observed.events, [EntityEventKind::TrackingStart]);
    Ok(())
}

#[test]
fn failing_status_sink_stops_further_holder_updates() -> Result<()> {
    let (mut holders, identity) = fixture(33)?;
    let mut observed = Observed::default();
    update(&mut holders, identity, &mut observed)?;
    let center = ChunkPos { x: 0, z: 0 };
    let changed = holders
        .schedule(LoadingLevelChange {
            position: center,
            previous: 33,
            level: 34,
        })?
        .context("holder demotion missing")?;
    holders.update_highest_allowed_status(changed)?;
    let mut fail = |_: ChunkPos, _: FullChunkStatus| -> Result<()> { anyhow::bail!("sink failed") };
    assert!(
        holders
            .status_driver(&mut fail)?
            .update_futures(changed)
            .is_err()
    );
    assert!(holders.status_driver(&mut fail).is_err());
    assert!(holders.retire_unloaded_holder(center).is_err());
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn tracked_holders_match_java_status_notifications() -> Result<()> {
    fn trace(name: &str, observed: &Observed) -> String {
        let statuses = observed
            .statuses
            .iter()
            .map(|(_, status)| match status {
                FullChunkStatus::Inaccessible => "INACCESSIBLE",
                FullChunkStatus::Full => "FULL",
                FullChunkStatus::BlockTicking => "BLOCK_TICKING",
                FullChunkStatus::EntityTicking => "ENTITY_TICKING",
            })
            .collect::<Vec<_>>()
            .join(",");
        format!("{name}|{statuses}")
    }

    let (mut holders, identity) = fixture(31)?;
    let mut lifecycle = Observed::with_entity();
    update(&mut holders, identity, &mut lifecycle)?;
    finish_tasks(&mut holders)?;
    drain(&mut holders, &mut lifecycle)?;
    level(&mut holders, 31, 32, &mut lifecycle)?;
    level(&mut holders, 32, 33, &mut lifecycle)?;
    level(&mut holders, 33, 34, &mut lifecycle)?;

    let (mut holders, identity) = fixture(33)?;
    let mut retired = Observed::with_entity();
    update(&mut holders, identity, &mut retired)?;
    finish_tasks(&mut holders)?;
    level(&mut holders, 33, unloaded_level(), &mut retired)?;
    let center = ChunkPos { x: 0, z: 0 };
    assert!(holders.retire_unloaded_holder(center)?);
    let replacement = holders
        .schedule(LoadingLevelChange {
            position: center,
            previous: unloaded_level(),
            level: 33,
        })?
        .context("replacement holder missing")?;
    holders.update_highest_allowed_status(replacement)?;
    drain(&mut holders, &mut retired)?;

    let java = crate::worldgen::postprocessing_java_results(
        "LoadingStatusCoordinatorOracle",
        include_str!("../tests/java/LoadingStatusCoordinatorOracle.java"),
        &[],
    );
    assert_eq!(
        java,
        [trace("lifecycle", &lifecycle), trace("retired", &retired)]
    );
    Ok(())
}
