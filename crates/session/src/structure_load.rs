//! Deliver structure-start notifications in the shared main executor.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use native_resources::packs::ResourceId;
use native_world::loaded::ChunkPos;

use crate::{
    loaded::LoadedSession, loading_holders::LoadingHolders, structure_check::StructureCheck,
    worldgen::saved_structure_starts::RestoredStructureStart,
};

use super::{TickingExecutorEvent, TickingPreparations};

const MAX_PENDING_STRUCTURE_LOADS: usize = 128;

/// Identifies one queued structure notification within a holder executor.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct StructureLoadId(pub(crate) u64);

/// The same loaded starts are retained by both the chunk worker and the
/// queued notification. The notification reads them when it actually runs.
pub(crate) struct LoadedStructureStarts {
    position: ChunkPos,
    starts: Mutex<BTreeMap<ResourceId, RestoredStructureStart>>,
}

impl LoadedStructureStarts {
    pub(crate) fn new(
        position: ChunkPos,
        starts: BTreeMap<ResourceId, RestoredStructureStart>,
    ) -> Self {
        Self {
            position,
            starts: Mutex::new(starts),
        }
    }
}

pub(super) struct StructureLoadTracker {
    owner: Arc<()>,
    next: u64,
    pending: BTreeMap<StructureLoadId, Arc<LoadedStructureStarts>>,
    check: StructureCheck,
}

impl TickingPreparations {
    #[cfg(test)]
    pub(crate) fn loaded_structures_for_test(
        &self,
        owner: &Arc<()>,
        position: ChunkPos,
    ) -> Result<Option<BTreeMap<ResourceId, i32>>> {
        let tracker = self
            .structure_loads
            .as_ref()
            .context("structure tracking is not initialized")?;
        ensure!(
            Arc::ptr_eq(&tracker.owner, owner),
            "structure tracking belongs to another session"
        );
        Ok(tracker.check.loaded_snapshot_for_test(position))
    }

    pub(crate) fn can_queue_structure_load(&self) -> bool {
        self.structure_loads
            .as_ref()
            .is_none_or(|tracker| tracker.pending.len() < MAX_PENDING_STRUCTURE_LOADS)
    }

    /// Enqueue before completing the structure stage. Already queued work
    /// retains the original chunk even if its holder is later demoted.
    pub(crate) fn queue_structure_load(
        &mut self,
        owner: &Arc<()>,
        starts: Arc<LoadedStructureStarts>,
    ) -> Result<StructureLoadId> {
        ensure!(
            self.entity.is_some(),
            "structure tracking requires an executor"
        );
        ensure!(
            self.can_queue_structure_load(),
            "structure notification queue is full"
        );
        if let Some(tracker) = &self.structure_loads {
            ensure!(
                Arc::ptr_eq(&tracker.owner, owner),
                "structure tracking belongs to another session"
            );
        }
        let tracker = self
            .structure_loads
            .get_or_insert_with(|| StructureLoadTracker {
                owner: Arc::clone(owner),
                next: 0,
                pending: BTreeMap::new(),
                check: StructureCheck::default(),
            });
        let id = StructureLoadId(tracker.next);
        tracker.next = tracker
            .next
            .checked_add(1)
            .context("structure notification identity exhausted")?;
        ensure!(
            tracker.pending.insert(id, starts).is_none(),
            "duplicate structure notification"
        );
        self.note_structure_load(id);
        Ok(id)
    }

    /// Consume only the event at the head of the shared executor. The map is
    /// read here, not at enqueue time, as in ServerLevel.onStructureStartsAvailable.
    pub(crate) fn dispatch_structure_load(
        &mut self,
        owner: &Arc<()>,
        id: StructureLoadId,
    ) -> Result<()> {
        ensure!(
            self.peek_executor_event() == Some(TickingExecutorEvent::StructureLoad(id)),
            "structure notification is not next in the executor"
        );
        let tracker = self
            .structure_loads
            .as_mut()
            .context("structure tracking is not initialized")?;
        ensure!(
            Arc::ptr_eq(&tracker.owner, owner),
            "structure tracking belongs to another session"
        );
        let starts = tracker
            .pending
            .get(&id)
            .context("structure notification is missing")?;
        let guard = starts
            .starts
            .lock()
            .map_err(|_| anyhow::anyhow!("structure starts are poisoned"))?;
        tracker.check.on_structure_load(starts.position, &*guard);
        drop(guard);
        tracker.pending.remove(&id);
        ensure!(
            self.consume_structure_load_event(id),
            "structure notification changed while dispatching"
        );
        Ok(())
    }
}

impl LoadedSession {
    /// Run the next structure callback for this session's holder executor.
    /// It does not load chunks or perform a structure search by itself.
    pub fn dispatch_saved_structure_load(
        &self,
        holders: &mut LoadingHolders,
        id: StructureLoadId,
    ) -> Result<()> {
        holders.dispatch_structure_load(self.generation_session_identity(), id)
    }
}

#[cfg(test)]
#[path = "structure_load_tests.rs"]
mod tests;
