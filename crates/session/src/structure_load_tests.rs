use native_core::beardifier::{BoundingBox, TerrainAdjustment};
use native_persistence::nbt::Tag;

use super::*;
use crate::{
    ticking_preparation::TickingRequestId, worldgen::saved_structure_starts::RestoredStructurePiece,
};

fn id(name: &str) -> ResourceId {
    ResourceId::parse(name).unwrap()
}

fn start(position: ChunkPos, references: i32, valid: bool) -> RestoredStructureStart {
    RestoredStructureStart::Present {
        chunk: position,
        references,
        adjustment: TerrainAdjustment::None,
        pieces: if valid {
            vec![RestoredStructurePiece::BuriedTreasure(BoundingBox {
                min: [0, 0, 0],
                max: [0, 0, 0],
            })]
        } else {
            Vec::new()
        },
        original: Tag::Compound(Vec::new()),
    }
}

fn deferred_trace() -> Result<Vec<String>> {
    let owner = Arc::new(());
    let other = Arc::new(());
    let position = ChunkPos { x: -3, z: 7 };
    let a = id("test:a");
    let b = id("test:b");
    let invalid = id("test:invalid");
    let starts = Arc::new(LoadedStructureStarts::new(
        position,
        BTreeMap::from([(a.clone(), start(position, 0, true))]),
    ));
    let weak = Arc::downgrade(&starts);
    let mut queue = TickingPreparations::with_entity_tracking();
    queue.note_block_queued(TickingRequestId(4));
    let load = queue.queue_structure_load(&owner, Arc::clone(&starts))?;
    queue.note_block_queued(TickingRequestId(5));
    assert!(queue.dispatch_structure_load(&owner, load).is_err());
    assert_eq!(
        queue.peek_executor_event(),
        Some(TickingExecutorEvent::BlockQueued(TickingRequestId(4)))
    );
    let mut trace = Vec::new();
    assert_eq!(
        queue.next_executor_event(),
        Some(TickingExecutorEvent::BlockQueued(TickingRequestId(4)))
    );
    trace.push("before");
    assert!(queue.dispatch_structure_load(&other, load).is_err());
    assert_eq!(
        queue.peek_executor_event(),
        Some(TickingExecutorEvent::StructureLoad(load))
    );
    assert_eq!(queue.next_executor_event(), None);
    {
        let mut values = starts.starts.lock().unwrap();
        values.clear();
        values.insert(b.clone(), start(position, 3, true));
        values.insert(invalid.clone(), start(position, 9, false));
    }
    drop(starts);
    assert!(weak.upgrade().is_some());
    queue.dispatch_structure_load(&owner, load)?;
    assert!(weak.upgrade().is_none());
    trace.push("load");
    assert_eq!(
        queue.next_executor_event(),
        Some(TickingExecutorEvent::BlockQueued(TickingRequestId(5)))
    );
    trace.push("after");
    assert_eq!(queue.peek_executor_event(), None);
    let check = &queue.structure_loads.as_ref().unwrap().check;
    let a_ref = check.loaded_reference_for_test(position, &a);
    let b_ref = check.loaded_reference_for_test(position, &b);
    let invalid_ref = check.loaded_reference_for_test(position, &invalid);
    let count = [a_ref, b_ref, invalid_ref]
        .iter()
        .filter(|value| value.is_some())
        .count();
    Ok(vec![format!(
        "deferred|{}|{}|{}|{}|{}",
        trace.join(","),
        count,
        b_ref.unwrap(),
        a_ref.is_some(),
        invalid_ref.is_some()
    )])
}

#[test]
fn callbacks_use_current_starts_and_keep_executor_order() -> Result<()> {
    assert_eq!(
        deferred_trace()?,
        ["deferred|before,load,after|1|3|false|false"]
    );
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn structure_load_executor_matches_java_26_3() -> Result<()> {
    let java = crate::worldgen::postprocessing_java_results(
        "StructureLoadExecutorOracle",
        include_str!("../tests/java/StructureLoadExecutorOracle.java"),
        &[],
    );
    assert_eq!(java[0], "stage|true|3|0");
    assert_eq!(deferred_trace()?, java[1..]);
    Ok(())
}

#[test]
fn queued_structure_notifications_apply_backpressure() -> Result<()> {
    let owner = Arc::new(());
    let starts = Arc::new(LoadedStructureStarts::new(
        ChunkPos { x: 0, z: 0 },
        BTreeMap::new(),
    ));
    let mut queue = TickingPreparations::with_entity_tracking();
    for _ in 0..MAX_PENDING_STRUCTURE_LOADS {
        queue.queue_structure_load(&owner, Arc::clone(&starts))?;
    }
    assert!(!queue.can_queue_structure_load());
    assert!(
        queue
            .queue_structure_load(&owner, Arc::clone(&starts))
            .is_err()
    );
    let Some(TickingExecutorEvent::StructureLoad(first)) = queue.peek_executor_event() else {
        anyhow::bail!("first structure callback is missing")
    };
    queue.dispatch_structure_load(&owner, first)?;
    assert!(queue.can_queue_structure_load());
    queue.queue_structure_load(&owner, starts)?;
    Ok(())
}
