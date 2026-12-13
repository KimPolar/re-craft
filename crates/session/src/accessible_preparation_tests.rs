use anyhow::Result;
use native_world::loaded::ChunkPos;

use super::*;
use crate::{
    accessible_chunk::{
        AccessibleState, GenerationFuture, GenerationFutureId, GenerationFutureResult,
    },
    ticking_preparation::{
        EntityListenerId, EntityRequestId, FullFuture, FullFutureId, FullFutureResult,
        TickingExecutorEvent, TickingFutureState, TickingRequestId,
    },
};

fn index(position: ChunkPos) -> usize {
    ((position.z + 2) * 5 + position.x + 2) as usize
}

fn label(state: AccessibleState) -> &'static str {
    match state {
        AccessibleState::Waiting => "waiting",
        AccessibleState::Available => "available",
        AccessibleState::Unavailable => "unavailable",
        AccessibleState::Exceptional => "exception",
    }
}

fn ticking_label(state: TickingFutureState) -> &'static str {
    match state {
        TickingFutureState::Waiting => "waiting",
        TickingFutureState::Available => "available",
        TickingFutureState::Unavailable => "unavailable",
        TickingFutureState::Exceptional => "exception",
    }
}

struct Fixture {
    queue: TickingPreparations,
    full: [FullFuture; 25],
    light: [GenerationFuture; 25],
}

impl Fixture {
    fn new(ready: bool, duplicate: bool) -> Self {
        let full = std::array::from_fn(|index| FullFuture {
            id: FullFutureId(index as u64 + 1),
            result: ready.then_some(FullFutureResult::Full),
        });
        let mut light = std::array::from_fn(|index| GenerationFuture {
            id: GenerationFutureId(index as u64 + 101),
            result: ready.then_some(GenerationFutureResult::ProtoChunk),
        });
        if duplicate {
            light[index(ChunkPos { x: 1, z: 1 })].id = GenerationFutureId(full[12].id.0);
            light[index(ChunkPos { x: 1, z: 1 })].result =
                ready.then_some(GenerationFutureResult::LevelChunk);
        }
        Self {
            queue: TickingPreparations::with_entity_tracking(),
            full,
            light,
        }
    }

    fn start_accessible(&mut self, id: AccessibleRequestId, center: ChunkPos) -> Result<()> {
        let full = &self.full;
        let light = &self.light;
        self.queue.start_accessible(id, center, |pos, stage| {
            let index = index(pos);
            if stage == GenerationStage::Full {
                let future = full[index];
                Some(GenerationFuture {
                    id: GenerationFutureId(future.id.0),
                    result: future.result.map(super::super::generation_result),
                })
            } else {
                assert_eq!(stage, GenerationStage::InitializeLight);
                Some(light[index])
            }
        })
    }

    fn start_block(&mut self, center: ChunkPos) -> Result<()> {
        let full = &self.full;
        self.queue
            .start(TickingRequestId(1), center, |pos| Some(full[index(pos)]))
    }

    fn start_entity(&mut self, center: ChunkPos) -> Result<()> {
        let full = &self.full;
        self.queue
            .start_entity(EntityRequestId(1), center, |pos| Some(full[index(pos)]))
    }

    fn finish_except(&mut self, last: GenerationFutureId) -> Result<()> {
        for future in self.full {
            let id = GenerationFutureId(future.id.0);
            if id != last {
                self.queue
                    .complete_generation_if_registered(id, GenerationFutureResult::LevelChunk)?;
            }
        }
        for future in self.light {
            if future.id != last {
                self.queue.complete_generation_if_registered(
                    future.id,
                    GenerationFutureResult::ProtoChunk,
                )?;
            }
        }
        Ok(())
    }

    fn events(&mut self) -> Vec<String> {
        let mut events = Vec::new();
        while let Some(event) = self.queue.next_executor_event() {
            match event {
                TickingExecutorEvent::BlockQueued(_) => events.push("block".into()),
                TickingExecutorEvent::EntityListener {
                    listener: EntityListenerId(0),
                    ..
                } => events.push("entity".into()),
                TickingExecutorEvent::AccessibleStatus(AccessibleListenerId(0)) => {
                    events.push("accessible".into())
                }
                TickingExecutorEvent::AccessibleStatus(AccessibleListenerId(id @ 1..=4)) => {
                    events.push(char::from(b'A' + (id - 1) as u8).to_string());
                }
                other => panic!("unexpected executor event {other:?}"),
            }
        }
        events
    }
}

fn trace() -> Result<Vec<String>> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut output = Vec::new();
    for name in ["success", "ready", "unavailable", "exception", "cancel"] {
        let mut fixture = Fixture::new(name == "ready", false);
        fixture.start_accessible(AccessibleRequestId(1), center)?;
        for listener in 1..=4 {
            fixture.queue.register_accessible_listener(
                AccessibleRequestId(1),
                AccessibleListenerId(listener),
            )?;
        }
        let last = GenerationFutureId(fixture.full[12].id.0);
        if name != "ready" {
            if name == "unavailable" || name == "exception" {
                fixture.queue.complete_generation(
                    fixture.light[index(ChunkPos { x: -1, z: -1 })].id,
                    if name == "unavailable" {
                        GenerationFutureResult::Unavailable
                    } else {
                        GenerationFutureResult::Exceptional
                    },
                )?;
            }
            fixture.finish_except(last)?;
            if name == "cancel" {
                assert!(fixture.queue.cancel_accessible(AccessibleRequestId(1))?);
            }
        }
        let before = fixture
            .queue
            .accessible_state(AccessibleRequestId(1))
            .unwrap();
        if name != "ready" {
            fixture
                .queue
                .complete_generation_if_registered(last, GenerationFutureResult::LevelChunk)?;
        }
        let after = fixture
            .queue
            .accessible_state(AccessibleRequestId(1))
            .unwrap();
        output.push(format!(
            "listeners|{name}|{}|{}|{}",
            label(before),
            label(after),
            fixture.events().join(",")
        ));
    }

    for order in ["ABE", "AEB", "BAE", "BEA", "EAB", "EBA"] {
        for duplicate in [false, true] {
            let mut fixture = Fixture::new(false, duplicate);
            for part in order.chars() {
                match part {
                    'A' => fixture.start_accessible(AccessibleRequestId(1), center)?,
                    'B' => fixture.start_block(center)?,
                    'E' => fixture.start_entity(center)?,
                    _ => unreachable!(),
                }
            }
            fixture
                .queue
                .register_accessible_listener(AccessibleRequestId(1), AccessibleListenerId(0))?;
            fixture
                .queue
                .register_entity_listener(EntityRequestId(1), EntityListenerId(0))?;
            let last = GenerationFutureId(fixture.full[12].id.0);
            fixture.finish_except(last)?;
            let before = format!(
                "{},{},{}",
                label(
                    fixture
                        .queue
                        .accessible_state(AccessibleRequestId(1))
                        .unwrap()
                ),
                ticking_label(fixture.queue.state(TickingRequestId(1)).unwrap()),
                ticking_label(fixture.queue.entity_state(EntityRequestId(1)).unwrap())
            );
            fixture
                .queue
                .complete_generation(last, GenerationFutureResult::LevelChunk)?;
            let after = format!(
                "{},{},{}",
                label(
                    fixture
                        .queue
                        .accessible_state(AccessibleRequestId(1))
                        .unwrap()
                ),
                ticking_label(fixture.queue.state(TickingRequestId(1)).unwrap()),
                ticking_label(fixture.queue.entity_state(EntityRequestId(1)).unwrap())
            );
            output.push(format!(
                "overlap|{order}|{duplicate}|{before}|{after}|{}",
                fixture.events().join(",")
            ));
        }
    }

    for reverse in [false, true] {
        let mut fixture = Fixture::new(false, false);
        let other = ChunkPos { x: 1, z: 0 };
        if reverse {
            fixture.start_accessible(AccessibleRequestId(2), other)?;
            fixture.start_accessible(AccessibleRequestId(1), center)?;
        } else {
            fixture.start_accessible(AccessibleRequestId(1), center)?;
            fixture.start_accessible(AccessibleRequestId(2), other)?;
        }
        fixture
            .queue
            .register_accessible_listener(AccessibleRequestId(1), AccessibleListenerId(1))?;
        fixture
            .queue
            .register_accessible_listener(AccessibleRequestId(2), AccessibleListenerId(2))?;
        let last = fixture.light[index(ChunkPos { x: 1, z: 1 })].id;
        fixture.finish_except(last)?;
        let before = format!(
            "{},{}",
            label(
                fixture
                    .queue
                    .accessible_state(AccessibleRequestId(1))
                    .unwrap()
            ),
            label(
                fixture
                    .queue
                    .accessible_state(AccessibleRequestId(2))
                    .unwrap()
            )
        );
        fixture
            .queue
            .complete_generation(last, GenerationFutureResult::ProtoChunk)?;
        let after = format!(
            "{},{}",
            label(
                fixture
                    .queue
                    .accessible_state(AccessibleRequestId(1))
                    .unwrap()
            ),
            label(
                fixture
                    .queue
                    .accessible_state(AccessibleRequestId(2))
                    .unwrap()
            )
        );
        output.push(format!(
            "adjacent|{reverse}|{before}|{after}|{}",
            fixture.events().join(",")
        ));
    }
    Ok(output)
}

#[test]
fn overlapping_futures_preserve_executor_order() -> Result<()> {
    let results = trace()?;
    assert!(results.iter().any(|row| row == "overlap|ABE|false|waiting,waiting,waiting|available,waiting,available|entity,block,accessible"));
    assert!(
        results
            .iter()
            .any(|row| row == "adjacent|false|waiting,waiting|available,available|B,A")
    );
    Ok(())
}

#[test]
fn cancelled_and_queued_status_callbacks_have_distinct_lifetimes() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut fixture = Fixture::new(false, false);
    let request = AccessibleRequestId(1);
    let first = AccessibleListenerId(1);
    let second = AccessibleListenerId(2);
    fixture.start_accessible(request, center)?;
    fixture.queue.register_accessible_listener(request, first)?;
    fixture
        .queue
        .register_accessible_listener(request, second)?;
    assert!(fixture.queue.cancel_accessible_listener(request, first)?);
    let last = GenerationFutureId(fixture.full[12].id.0);
    fixture.finish_except(last)?;
    fixture
        .queue
        .complete_generation(last, GenerationFutureResult::LevelChunk)?;
    assert!(!fixture.queue.cancel_accessible_listener(request, second)?);
    assert!(
        fixture
            .queue
            .forget_full_future(FullFutureId(last.0))
            .is_err()
    );
    assert!(fixture.queue.retire_accessible(request)?);
    fixture.queue.prune_unused_generation_futures();
    assert_eq!(fixture.queue.tracked_full_future_count(), 0);
    assert_eq!(
        fixture.queue.next_executor_event(),
        Some(TickingExecutorEvent::AccessibleStatus(second))
    );
    assert!(!fixture.queue.forget_full_future(FullFutureId(last.0))?);
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn overlapping_accessible_futures_match_java_26_3() -> Result<()> {
    let expected = crate::worldgen::postprocessing_java_results(
        "AccessibleOverlapOracle",
        include_str!("../tests/java/AccessibleOverlapOracle.java"),
        &[],
    );
    assert_eq!(trace()?, expected);
    Ok(())
}
