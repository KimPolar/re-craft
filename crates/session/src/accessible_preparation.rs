//! Accessible-chunk futures sharing sources and executor order with ticking.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Result, ensure};
use native_world::loaded::ChunkPos;

use crate::{
    accessible_chunk::{
        AccessibleChunk, AccessibleState, GenerationFuture, GenerationFutureId,
        GenerationFutureResult,
    },
    worldgen::schedule::GenerationStage,
};

use super::{FullFutureId, FullSubscriber, TickingPreparations};

#[path = "accessible_confirmation.rs"]
mod confirmation;
pub use confirmation::{
    AccessibleConfirmationLinks, AccessibleStatusNotification, TickingStatusFuture,
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct AccessibleRequestId(pub u64);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct AccessibleListenerId(pub u64);

struct AccessibleRequest {
    center: ChunkPos,
    preparation: AccessibleChunk,
    listeners: Vec<AccessibleListenerId>,
    status_identity: Option<Arc<()>>,
}

#[derive(Default)]
pub(super) struct AccessibleTracker {
    requests: BTreeMap<AccessibleRequestId, AccessibleRequest>,
    claimed_listeners: BTreeSet<AccessibleListenerId>,
    next_listener: u64,
}

impl TickingPreparations {
    pub(super) fn ensure_accessible_tracker(&mut self) {
        self.accessible.get_or_insert_with(Default::default);
    }

    /// Start an accessible request using the real generation-stage futures.
    /// Sources are shared with block and entity requests, including their
    /// completion order. No chunk is marked ready by requesting it.
    pub fn start_accessible(
        &mut self,
        id: AccessibleRequestId,
        center: ChunkPos,
        mut request: impl FnMut(ChunkPos, GenerationStage) -> Option<GenerationFuture>,
    ) -> Result<()> {
        ensure!(
            self.entity.is_some(),
            "accessible tracking requires an executor"
        );
        ensure!(
            self.accessible
                .as_ref()
                .is_none_or(|tracker| !tracker.requests.contains_key(&id)),
            "accessible request identity is already registered"
        );
        let mut inconsistent = false;
        let preparation = AccessibleChunk::start(center, |position, stage| {
            let mut future = request(position, stage)?;
            if let Some(known) = self.futures.get(&FullFutureId(future.id.0)) {
                match (*known, future.result) {
                    (Some(expected), Some(observed)) if expected != observed => inconsistent = true,
                    (Some(expected), None) => future.result = Some(expected),
                    (None, Some(_)) => inconsistent = true,
                    _ => {}
                }
            }
            Some(future)
        })?;
        ensure!(
            !inconsistent,
            "shared generation future observations disagree"
        );
        for (_, _, future) in preparation.dependencies() {
            self.futures
                .entry(FullFutureId(future.id.0))
                .or_insert(future.result);
        }
        if preparation.state() == AccessibleState::Waiting {
            let mut subscribed = [FullFutureId(0); 9];
            let mut count = 0;
            for (_, _, future) in preparation.dependencies() {
                let source = FullFutureId(future.id.0);
                if future.result.is_none() && !subscribed[..count].contains(&source) {
                    subscribed[count] = source;
                    count += 1;
                    self.subscribers
                        .entry(source)
                        .or_default()
                        .push(FullSubscriber::Accessible(id));
                }
            }
        }
        self.accessible
            .get_or_insert_with(Default::default)
            .requests
            .insert(
                id,
                AccessibleRequest {
                    center,
                    preparation,
                    listeners: Vec::new(),
                    status_identity: None,
                },
            );
        Ok(())
    }

    pub fn accessible_state(&self, id: AccessibleRequestId) -> Option<AccessibleState> {
        self.accessible
            .as_ref()?
            .requests
            .get(&id)
            .map(|entry| entry.preparation.state())
    }

    /// Subscribe a status confirmation. A successful future queues the
    /// callback at its current executor position; failed futures queue none.
    pub fn register_accessible_listener(
        &mut self,
        id: AccessibleRequestId,
        listener: AccessibleListenerId,
    ) -> Result<()> {
        let tracker = self
            .accessible
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("accessible tracking is not enabled"))?;
        let request = tracker
            .requests
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("accessible future is missing"))?;
        ensure!(
            !tracker.claimed_listeners.contains(&listener),
            "accessible listener identity is already in use"
        );
        match request.preparation.state() {
            AccessibleState::Waiting => {
                tracker.claimed_listeners.insert(listener);
                request.listeners.push(listener);
            }
            AccessibleState::Available => {
                tracker.claimed_listeners.insert(listener);
                self.note_accessible_status(listener);
            }
            AccessibleState::Unavailable | AccessibleState::Exceptional => {}
        }
        Ok(())
    }

    /// Cancel only a still-pending confirmation. A callback already enqueued
    /// by a successful future remains in the executor after cancellation.
    pub fn cancel_accessible_listener(
        &mut self,
        id: AccessibleRequestId,
        listener: AccessibleListenerId,
    ) -> Result<bool> {
        let tracker = self
            .accessible
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("accessible tracking is not enabled"))?;
        let request = tracker
            .requests
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("accessible future is missing"))?;
        let Some(index) = request
            .listeners
            .iter()
            .position(|&entry| entry == listener)
        else {
            return Ok(false);
        };
        request.listeners.remove(index);
        tracker.claimed_listeners.remove(&listener);
        Ok(true)
    }

    /// Complete the exposed future as unloaded on holder demotion. Its source
    /// futures may still finish, but cannot enqueue its cancelled listeners.
    pub fn cancel_accessible(&mut self, id: AccessibleRequestId) -> Result<bool> {
        let tracker = self
            .accessible
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("accessible tracking is not enabled"))?;
        let request = tracker
            .requests
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("accessible future is missing"))?;
        if !request.preparation.cancel() {
            return Ok(false);
        }
        for listener in request.listeners.drain(..) {
            tracker.claimed_listeners.remove(&listener);
        }
        Ok(true)
    }

    pub(super) fn complete_accessible_dependency(
        &mut self,
        id: AccessibleRequestId,
        source: GenerationFutureId,
        result: GenerationFutureResult,
    ) -> Result<()> {
        let tracker = self.accessible.as_mut().expect("accessible tracker exists");
        let request = tracker
            .requests
            .get_mut(&id)
            .expect("registered accessible request");
        request.preparation.complete(source, result)?;
        let state = request.preparation.state();
        if state == AccessibleState::Waiting {
            return Ok(());
        }
        let listeners = std::mem::take(&mut request.listeners);
        if state == AccessibleState::Available {
            // A dependent allOf completion runs thenAccept listeners in the
            // observed Java order, unlike direct completion of the future.
            for listener in listeners {
                self.note_accessible_status(listener);
            }
        } else {
            for listener in listeners {
                tracker.claimed_listeners.remove(&listener);
            }
        }
        Ok(())
    }

    pub(super) fn release_accessible_listener(&mut self, listener: AccessibleListenerId) {
        self.accessible
            .as_mut()
            .expect("accessible tracker exists")
            .claimed_listeners
            .remove(&listener);
    }

    pub(super) fn claim_accessible_listener(
        &mut self,
        listener: AccessibleListenerId,
    ) -> Result<()> {
        let tracker = self
            .accessible
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("accessible tracking is not enabled"))?;
        ensure!(
            tracker.claimed_listeners.insert(listener),
            "status listener identity is already in use"
        );
        Ok(())
    }

    pub(super) fn allocate_accessible_listener(&mut self) -> Result<AccessibleListenerId> {
        let tracker = self
            .accessible
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("accessible tracking is not enabled"))?;
        loop {
            let listener = AccessibleListenerId(tracker.next_listener);
            tracker.next_listener = tracker
                .next_listener
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("accessible listener identity overflow"))?;
            if !tracker.claimed_listeners.contains(&listener) {
                return Ok(listener);
            }
        }
    }

    /// Discard a completed request after its holder no longer references it.
    /// Already queued status callbacks remain in the executor. After retiring
    /// a batch, call `prune_unused_generation_futures` to reclaim source IDs.
    pub fn retire_accessible(&mut self, id: AccessibleRequestId) -> Result<bool> {
        let tracker = self
            .accessible
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("accessible tracking is not enabled"))?;
        let Some(request) = tracker.requests.get(&id) else {
            return Ok(false);
        };
        ensure!(
            request.preparation.state() != AccessibleState::Waiting && request.listeners.is_empty(),
            "accessible request still has pending work"
        );
        let sources: Vec<_> = request
            .preparation
            .dependencies()
            .map(|(_, _, future)| FullFutureId(future.id.0))
            .collect();
        tracker.requests.remove(&id);
        for source in sources {
            if let Some(subscribers) = self.subscribers.get_mut(&source) {
                subscribers.retain(|&subscriber| subscriber != FullSubscriber::Accessible(id));
                if subscribers.is_empty() {
                    self.subscribers.remove(&source);
                }
            }
        }
        Ok(true)
    }

    pub(super) fn accessible_future_is_unused(&self, id: FullFutureId) -> bool {
        self.accessible.as_ref().is_none_or(|tracker| {
            tracker.requests.values().all(|request| {
                request
                    .preparation
                    .dependencies()
                    .all(|(_, _, future)| future.id.0 != id.0)
            })
        })
    }

    pub(super) fn collect_accessible_futures(&self, used: &mut BTreeSet<FullFutureId>) {
        if let Some(tracker) = &self.accessible {
            for request in tracker.requests.values() {
                used.extend(
                    request
                        .preparation
                        .dependencies()
                        .map(|(_, _, future)| FullFutureId(future.id.0)),
                );
            }
        }
    }

    pub(super) fn collect_accessible_full_positions(&self, positions: &mut BTreeSet<ChunkPos>) {
        if let Some(tracker) = &self.accessible {
            for request in tracker.requests.values() {
                positions.extend(request.preparation.dependencies().filter_map(
                    |(position, stage, future)| {
                        (stage == GenerationStage::Full
                            && matches!(
                                future.result,
                                None | Some(GenerationFutureResult::LevelChunk)
                            ))
                        .then_some(position)
                    },
                ));
            }
        }
    }
}

#[cfg(test)]
#[path = "accessible_preparation_tests.rs"]
mod tests;
