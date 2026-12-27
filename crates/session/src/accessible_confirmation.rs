//! Bind accessible and ticking futures to holder status confirmations.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Weak},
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

use super::super::{EntityRequestId, TickingFutureState, TickingRequestId};
use super::{AccessibleListenerId, AccessibleRequestId, TickingPreparations};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TickingStatusRequest {
    Block(TickingRequestId),
    Entity(EntityRequestId),
}

/// The exact ticking future and executor used to confirm a holder status.
/// A new future at the same request ID cannot satisfy an older handle.
#[derive(Clone, Debug)]
pub struct TickingStatusFuture {
    request: TickingStatusRequest,
    queue_identity: Weak<()>,
    source_identity: Weak<()>,
}

#[derive(Clone, Copy)]
enum StatusRequest {
    Accessible(AccessibleRequestId),
    Ticking(TickingStatusRequest),
}

impl StatusRequest {
    fn identity<'a>(&self, queue: &'a TickingPreparations) -> Option<&'a Arc<()>> {
        match *self {
            StatusRequest::Accessible(id) => queue
                .accessible
                .as_ref()
                .and_then(|tracker| tracker.requests.get(&id))
                .and_then(|request| request.status_identity.as_ref()),
            StatusRequest::Ticking(TickingStatusRequest::Block(id)) => {
                queue.block_status_identity(id)
            }
            StatusRequest::Ticking(TickingStatusRequest::Entity(id)) => {
                queue.entity_status_identity(id)
            }
        }
    }
}

impl TickingPreparations {
    /// Capture the current block-ticking future's identity before subscribing.
    pub fn block_status_future(&self, id: TickingRequestId) -> Result<TickingStatusFuture> {
        Ok(TickingStatusFuture {
            request: TickingStatusRequest::Block(id),
            queue_identity: Arc::downgrade(&self.identity),
            source_identity: Arc::downgrade(
                self.block_status_identity(id)
                    .context("ticking future is missing")?,
            ),
        })
    }

    /// Capture the current entity-ticking future's identity before subscribing.
    pub fn entity_status_future(&mut self, id: EntityRequestId) -> Result<TickingStatusFuture> {
        let source_identity = self.ensure_entity_status_identity(id)?;
        Ok(TickingStatusFuture {
            request: TickingStatusRequest::Entity(id),
            queue_identity: Arc::downgrade(&self.identity),
            source_identity,
        })
    }
}

struct Binding {
    position: ChunkPos,
    request: StatusRequest,
    source_identity: Weak<()>,
    confirmation: StatusConfirmation,
}

impl Binding {
    fn source_is_current(&self, queue: &TickingPreparations) -> bool {
        self.request
            .identity(queue)
            .is_some_and(|identity| Weak::ptr_eq(&self.source_identity, &Arc::downgrade(identity)))
    }
}

/// Outstanding holder confirmations for one shared chunk executor.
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
            .as_mut()
            .and_then(|tracker| tracker.requests.get_mut(&request))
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
        let source_identity =
            Arc::downgrade(entry.status_identity.get_or_insert_with(|| Arc::new(())));
        let listener = queue.allocate_accessible_listener()?;
        queue.register_accessible_listener(request, listener)?;
        self.by_confirmation.insert(confirmation.clone(), listener);
        self.by_listener.insert(
            listener,
            Binding {
                position,
                request: StatusRequest::Accessible(request),
                source_identity,
                confirmation,
            },
        );
        Ok(FutureObservation::Pending)
    }

    /// Subscribe a block- or entity-ticking confirmation to its exact future.
    /// Success queues the status on the same executor as accessible status,
    /// block preparation, and player-loading releases.
    pub fn subscribe_ticking(
        &mut self,
        queue: &mut TickingPreparations,
        future: TickingStatusFuture,
        position: ChunkPos,
        confirmation: StatusConfirmation,
    ) -> Result<FutureObservation> {
        self.check_queue(queue)?;
        ensure!(
            !self.by_confirmation.contains_key(&confirmation),
            "status confirmation is already subscribed"
        );
        ensure!(
            Weak::ptr_eq(&future.queue_identity, &Arc::downgrade(&queue.identity)),
            "ticking future belongs to another executor"
        );
        let request = StatusRequest::Ticking(future.request);
        ensure!(
            request.identity(queue).is_some_and(|identity| Weak::ptr_eq(
                &future.source_identity,
                &Arc::downgrade(identity)
            )),
            "ticking future is no longer current"
        );
        let (center, state, status) = match future.request {
            TickingStatusRequest::Block(id) => (
                queue.block_status_center(id),
                queue.state(id),
                FullChunkStatus::BlockTicking,
            ),
            TickingStatusRequest::Entity(id) => (
                queue.entity_status_center(id),
                queue.entity_state(id),
                FullChunkStatus::EntityTicking,
            ),
        };
        ensure!(
            confirmation.status() == status,
            "status confirmation differs from future"
        );
        ensure!(center == Some(position), "status holder position differs");
        match state.context("ticking future is missing")? {
            TickingFutureState::Unavailable => {
                return Ok(FutureObservation::Completed(FutureCompletion::Unavailable));
            }
            TickingFutureState::Exceptional => {
                return Ok(FutureObservation::Completed(FutureCompletion::Exceptional));
            }
            TickingFutureState::Waiting | TickingFutureState::Available => {}
        }
        queue.ensure_accessible_tracker();
        let listener = queue.allocate_accessible_listener()?;
        match future.request {
            TickingStatusRequest::Block(id) => {
                queue.register_block_status_listener(id, listener)?
            }
            TickingStatusRequest::Entity(id) => {
                queue.register_entity_status_listener(id, listener)?
            }
        }
        self.by_confirmation.insert(confirmation.clone(), listener);
        self.by_listener.insert(
            listener,
            Binding {
                position,
                request,
                source_identity: future.source_identity,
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
        let (state, cancelled) = if !binding.source_is_current(queue) {
            (None, false)
        } else {
            match binding.request {
                StatusRequest::Accessible(id) => {
                    let state = queue.accessible_state(id);
                    let cancelled = if state.is_some() {
                        queue.cancel_accessible_listener(id, listener)?
                    } else {
                        false
                    };
                    (
                        state.map(|state| state == AccessibleState::Available),
                        cancelled,
                    )
                }
                StatusRequest::Ticking(TickingStatusRequest::Block(id)) => {
                    let state = queue.state(id);
                    let cancelled = if state.is_some() {
                        queue.cancel_block_status_listener(id, listener)?
                    } else {
                        false
                    };
                    (
                        state.map(|state| state == TickingFutureState::Available),
                        cancelled,
                    )
                }
                StatusRequest::Ticking(TickingStatusRequest::Entity(id)) => {
                    let state = queue.entity_state(id);
                    let cancelled = if state.is_some() {
                        queue.cancel_entity_status_listener(id, listener)?
                    } else {
                        false
                    };
                    (
                        state.map(|state| state == TickingFutureState::Available),
                        cancelled,
                    )
                }
            }
        };
        let claimed = queue
            .accessible
            .as_ref()
            .is_some_and(|tracker| tracker.claimed_listeners.contains(&listener));
        if !claimed && state != Some(true) {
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
        let succeeded = if !binding.source_is_current(queue) {
            None
        } else {
            match binding.request {
                StatusRequest::Accessible(id) => queue
                    .accessible_state(id)
                    .map(|state| state == AccessibleState::Available),
                StatusRequest::Ticking(TickingStatusRequest::Block(id)) => queue
                    .state(id)
                    .map(|state| state == TickingFutureState::Available),
                StatusRequest::Ticking(TickingStatusRequest::Entity(id)) => queue
                    .entity_state(id)
                    .map(|state| state == TickingFutureState::Available),
            }
        };
        if let Some(succeeded) = succeeded {
            ensure!(succeeded, "status future did not succeed");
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

    pub(crate) fn contains_listener(&self, listener: AccessibleListenerId) -> bool {
        self.by_listener.contains_key(&listener)
    }
}

/// A FULL, block-ticking, or entity-ticking status callback already removed
/// from the shared executor queue.
pub struct AccessibleStatusNotification {
    position: ChunkPos,
    confirmation: StatusConfirmation,
}

impl AccessibleStatusNotification {
    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn status(&self) -> FullChunkStatus {
        self.confirmation.status()
    }

    /// Update the original holder's bookkeeping if it is still current. The
    /// notification must still be applied when this returns false.
    pub fn acknowledge(&self, holder: &mut HolderStatus) -> Result<bool> {
        holder.acknowledge_queued(&self.confirmation)
    }
}
