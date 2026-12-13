//! Bind accessible futures to holder status confirmations.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use native_world::loaded::ChunkPos;

use crate::{
    accessible_chunk::AccessibleState,
    chunk_visibility::{
        FullChunkStatus, FullStatusConfirmation, FutureCompletion, FutureObservation, HolderStatus,
        StatusConfirmation,
    },
};

use super::{AccessibleListenerId, AccessibleRequestId, TickingPreparations};

struct Binding {
    position: ChunkPos,
    request: AccessibleRequestId,
    confirmation: StatusConfirmation,
}

/// Outstanding accessible confirmations for one shared chunk executor.
/// Queued notifications survive later holder demotion or replacement.
pub struct AccessibleConfirmationLinks {
    queue_identity: Arc<()>,
    by_confirmation: HashMap<StatusConfirmation, AccessibleListenerId>,
    by_listener: BTreeMap<AccessibleListenerId, Binding>,
}

impl AccessibleConfirmationLinks {
    pub fn new(queue: &TickingPreparations) -> Result<Self> {
        ensure!(
            queue.entity.is_some(),
            "accessible tracking requires an executor"
        );
        Ok(Self {
            queue_identity: Arc::clone(&queue.identity),
            by_confirmation: HashMap::new(),
            by_listener: BTreeMap::new(),
        })
    }

    fn check_queue(&self, queue: &TickingPreparations) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.queue_identity, &queue.identity),
            "accessible confirmations belong to another executor"
        );
        Ok(())
    }

    /// Subscribe the holder's FULL confirmation to its actual accessible
    /// future. Successful futures queue their notification directly in the
    /// shared executor, so they return Pending until that event is dispatched.
    /// The caller must not separately complete the same confirmation token.
    pub fn subscribe(
        &mut self,
        queue: &mut TickingPreparations,
        request: AccessibleRequestId,
        position: ChunkPos,
        confirmation: FullStatusConfirmation,
    ) -> Result<FutureObservation> {
        self.check_queue(queue)?;
        let confirmation = confirmation.into_confirmation();
        ensure!(
            !self.by_confirmation.contains_key(&confirmation),
            "accessible confirmation is already subscribed"
        );
        let entry = queue
            .accessible
            .as_ref()
            .and_then(|tracker| tracker.requests.get(&request))
            .context("accessible future is missing")?;
        ensure!(
            entry.center == position,
            "accessible holder position differs"
        );
        match entry.preparation.state() {
            AccessibleState::Unavailable => {
                return Ok(FutureObservation::Completed(FutureCompletion::Unavailable));
            }
            AccessibleState::Exceptional => {
                return Ok(FutureObservation::Completed(FutureCompletion::Exceptional));
            }
            AccessibleState::Waiting | AccessibleState::Available => {}
        }
        let listener = queue.allocate_accessible_listener()?;
        queue.register_accessible_listener(request, listener)?;
        self.by_confirmation.insert(confirmation.clone(), listener);
        self.by_listener.insert(
            listener,
            Binding {
                position,
                request,
                confirmation,
            },
        );
        Ok(FutureObservation::Pending)
    }

    /// Remove an unqueued confirmation. A notification already in the shared
    /// executor keeps its binding until it is dispatched.
    pub fn cancel(
        &mut self,
        queue: &mut TickingPreparations,
        confirmation: &StatusConfirmation,
    ) -> Result<bool> {
        self.check_queue(queue)?;
        let Some(&listener) = self.by_confirmation.get(confirmation) else {
            return Ok(false);
        };
        let binding = self
            .by_listener
            .get(&listener)
            .expect("confirmation binding exists");
        let state = queue.accessible_state(binding.request);
        let cancelled = if state.is_some() {
            queue.cancel_accessible_listener(binding.request, listener)?
        } else {
            false
        };
        let claimed = queue
            .accessible
            .as_ref()
            .is_some_and(|tracker| tracker.claimed_listeners.contains(&listener));
        if !claimed && state != Some(AccessibleState::Available) {
            self.by_listener.remove(&listener);
            self.by_confirmation.remove(confirmation);
        }
        Ok(cancelled)
    }

    /// Consume an `AccessibleStatus` event immediately after popping it,
    /// before other holder updates. Apply it even if its holder has gone away.
    pub fn take_queued(
        &mut self,
        queue: &TickingPreparations,
        listener: AccessibleListenerId,
    ) -> Result<AccessibleStatusNotification> {
        self.check_queue(queue)?;
        ensure!(
            !queue
                .accessible
                .as_ref()
                .is_some_and(|tracker| tracker.claimed_listeners.contains(&listener)),
            "accessible notification has not been popped from the executor"
        );
        let binding = self
            .by_listener
            .get(&listener)
            .context("accessible confirmation is missing")?;
        if let Some(state) = queue.accessible_state(binding.request) {
            ensure!(
                state == AccessibleState::Available,
                "accessible future did not succeed"
            );
        }
        let binding = self
            .by_listener
            .remove(&listener)
            .expect("confirmation binding exists");
        self.by_confirmation.remove(&binding.confirmation);
        Ok(AccessibleStatusNotification {
            position: binding.position,
            confirmation: binding.confirmation,
        })
    }

    pub fn pending_len(&self) -> usize {
        self.by_listener.len()
    }
}

/// A status callback already removed from the shared executor queue.
pub struct AccessibleStatusNotification {
    position: ChunkPos,
    confirmation: StatusConfirmation,
}

impl AccessibleStatusNotification {
    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn status(&self) -> FullChunkStatus {
        FullChunkStatus::Full
    }

    /// Update the original holder's bookkeeping if it is still current. The
    /// notification must still be applied when this returns false.
    pub fn acknowledge(&self, holder: &mut HolderStatus) -> Result<bool> {
        holder.acknowledge_queued(&self.confirmation)
    }
}
