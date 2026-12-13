//! Holder status confirmations used by Java's entity visibility updates.
//!
//! A holder's requested status, its futures, and the status delivered to the
//! entity manager are separate. In particular, cancelling a confirmation
//! cannot retract a notification that has already entered the executor queue.

use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use anyhow::{Result, ensure};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum FullChunkStatus {
    Inaccessible,
    Full,
    BlockTicking,
    EntityTicking,
}

impl FullChunkStatus {
    pub fn from_ticket_level(level: i32) -> Self {
        match level {
            ..=31 => Self::EntityTicking,
            32 => Self::BlockTicking,
            33 => Self::Full,
            _ => Self::Inaccessible,
        }
    }

    pub fn visibility(self) -> EntityVisibility {
        match self {
            Self::Inaccessible => EntityVisibility::Hidden,
            Self::Full | Self::BlockTicking => EntityVisibility::Tracked,
            Self::EntityTicking => EntityVisibility::Ticking,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntityVisibility {
    Hidden,
    Tracked,
    Ticking,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FutureCompletion {
    Available,
    Unavailable,
    Exceptional,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FutureObservation {
    Pending,
    Completed(FutureCompletion),
}

/// Identifies one confirmation belonging to one particular live holder.
#[derive(Clone, Debug)]
pub struct StatusConfirmation {
    owner: Arc<()>,
    sequence: u64,
    status: FullChunkStatus,
}

impl StatusConfirmation {
    /// Confirmations from different holder instances are never interchangeable.
    pub fn same_confirmation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner)
            && self.sequence == other.sequence
            && self.status == other.status
    }

    pub fn status(&self) -> FullChunkStatus {
        self.status
    }
}

impl PartialEq for StatusConfirmation {
    fn eq(&self, other: &Self) -> bool {
        self.same_confirmation(other)
    }
}

impl Eq for StatusConfirmation {}

impl Hash for StatusConfirmation {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::ptr::hash(Arc::as_ptr(&self.owner), state);
        self.sequence.hash(state);
        self.status.hash(state);
    }
}

/// A confirmation proven to belong to the holder's FULL status.
#[derive(Clone, Debug)]
pub struct FullStatusConfirmation(StatusConfirmation);

impl TryFrom<StatusConfirmation> for FullStatusConfirmation {
    type Error = anyhow::Error;

    fn try_from(confirmation: StatusConfirmation) -> Result<Self> {
        ensure!(
            confirmation.status == FullChunkStatus::Full,
            "accessible confirmation must belong to FULL status"
        );
        Ok(Self(confirmation))
    }
}

impl FullStatusConfirmation {
    pub(crate) fn into_confirmation(self) -> StatusConfirmation {
        self.0
    }
}

struct PendingConfirmation {
    sequence: u64,
    status: FullChunkStatus,
    source_completed: bool,
    confirmation_completed: bool,
}

/// Connect holder updates to their real futures and the shared main executor.
/// Prepared futures must be the actual accessible, block-ticking, and
/// entity-ticking futures; their ticket levels alone do not prove completion.
pub trait HolderStatusCallbacks {
    type Future;

    fn prepare_future(&mut self, status: FullChunkStatus) -> Result<Self::Future>;
    /// Register against this exact future and atomically report an already
    /// completed result. Later completion must be delivered with the token.
    fn subscribe(
        &mut self,
        future: Self::Future,
        confirmation: StatusConfirmation,
    ) -> Result<FutureObservation>;
    /// Cancel a still-pending confirmation. An already queued notification
    /// must not be removed from the executor.
    fn cancel_confirmation(
        &mut self,
        status: FullChunkStatus,
        confirmation: &StatusConfirmation,
    ) -> Result<()>;
    fn demote_future(&mut self, status: FullChunkStatus) -> Result<()>;
    /// Enqueue the status callback in the same executor as other chunk work.
    fn enqueue_notification(&mut self, status: FullChunkStatus) -> Result<()>;
    /// Demotions call the entity manager immediately, before queued callbacks.
    fn notify_immediately(&mut self, status: FullChunkStatus) -> Result<()>;
}

/// Tracks the confirmation owned by a single live holder. Queued callbacks
/// belong to the caller's executor and may execute after a later demotion.
pub struct HolderStatus {
    owner: Arc<()>,
    applied: FullChunkStatus,
    pending: Option<PendingConfirmation>,
    next_sequence: u64,
    failed: bool,
}

impl Default for HolderStatus {
    fn default() -> Self {
        Self {
            owner: Arc::new(()),
            applied: FullChunkStatus::Inaccessible,
            pending: None,
            next_sequence: 0,
            failed: false,
        }
    }
}

impl HolderStatus {
    /// This is the last applied ticket status, not the entity manager's
    /// observed visibility; queued notifications must be delivered separately.
    pub fn applied(&self) -> FullChunkStatus {
        self.applied
    }

    pub fn update<C: HolderStatusCallbacks>(
        &mut self,
        level: i32,
        callbacks: &mut C,
    ) -> Result<()> {
        ensure!(!self.failed, "holder status tracking has already failed");
        if let Err(error) = self.update_inner(FullChunkStatus::from_ticket_level(level), callbacks)
        {
            self.failed = true;
            return Err(error);
        }
        Ok(())
    }

    /// Deliver a completion for the original holder and future. A completion
    /// for an older cancelled confirmation is ignored, but a callback already
    /// queued by a successful confirmation is never removed here. Returns true
    /// only when this is the first completion of the current source future.
    pub fn complete<C: HolderStatusCallbacks>(
        &mut self,
        token: &StatusConfirmation,
        completion: FutureCompletion,
        callbacks: &mut C,
    ) -> Result<bool> {
        ensure!(!self.failed, "holder status tracking has already failed");
        match self.complete_inner(token, completion, callbacks) {
            Ok(completed) => Ok(completed),
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    /// A shared executor already queued this confirmation's notification at
    /// source completion. Mark it delivered without queueing it a second time.
    /// A notification for a demoted or replaced holder still belongs to the
    /// executor but does not update this holder's current confirmation.
    pub fn acknowledge_queued(&mut self, token: &StatusConfirmation) -> Result<bool> {
        ensure!(!self.failed, "holder status tracking has already failed");
        if !Arc::ptr_eq(&self.owner, &token.owner) {
            return Ok(false);
        }
        let Some(pending) = &mut self.pending else {
            return Ok(false);
        };
        if pending.sequence != token.sequence || pending.status != token.status {
            return Ok(false);
        }
        if pending.source_completed {
            if !pending.confirmation_completed {
                self.failed = true;
                anyhow::bail!("a failed source cannot queue a status confirmation");
            }
            return Ok(false);
        }
        pending.source_completed = true;
        pending.confirmation_completed = true;
        Ok(true)
    }

    fn update_inner<C: HolderStatusCallbacks>(
        &mut self,
        next: FullChunkStatus,
        callbacks: &mut C,
    ) -> Result<()> {
        for status in [
            FullChunkStatus::Full,
            FullChunkStatus::BlockTicking,
            FullChunkStatus::EntityTicking,
        ] {
            if self.applied < status && next >= status {
                let future = callbacks.prepare_future(status)?;
                self.cancel_pending(callbacks)?;
                let sequence = self.next_sequence;
                self.next_sequence = self.next_sequence.checked_add(1).ok_or_else(|| {
                    anyhow::anyhow!("holder status confirmation identity exhausted")
                })?;
                self.pending = Some(PendingConfirmation {
                    sequence,
                    status,
                    source_completed: false,
                    confirmation_completed: false,
                });
                let token = StatusConfirmation {
                    owner: Arc::clone(&self.owner),
                    sequence,
                    status,
                };
                if let FutureObservation::Completed(completion) =
                    callbacks.subscribe(future, token.clone())?
                {
                    self.complete_inner(&token, completion, callbacks)?;
                }
            } else if self.applied >= status && next < status {
                callbacks.demote_future(status)?;
            }
        }
        if next < self.applied {
            self.cancel_pending(callbacks)?;
            callbacks.notify_immediately(next)?;
        }
        self.applied = next;
        Ok(())
    }

    fn cancel_pending<C: HolderStatusCallbacks>(&mut self, callbacks: &mut C) -> Result<()> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        if !pending.confirmation_completed {
            callbacks.cancel_confirmation(
                pending.status,
                &StatusConfirmation {
                    owner: Arc::clone(&self.owner),
                    sequence: pending.sequence,
                    status: pending.status,
                },
            )?;
        }
        Ok(())
    }

    fn complete_inner<C: HolderStatusCallbacks>(
        &mut self,
        token: &StatusConfirmation,
        completion: FutureCompletion,
        callbacks: &mut C,
    ) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.owner, &token.owner),
            "status confirmation belongs to another holder"
        );
        let Some(pending) = &mut self.pending else {
            return Ok(false);
        };
        if pending.sequence != token.sequence
            || pending.status != token.status
            || pending.source_completed
        {
            return Ok(false);
        }
        pending.source_completed = true;
        if completion == FutureCompletion::Available {
            pending.confirmation_completed = true;
            callbacks.enqueue_notification(pending.status)?;
        }
        Ok(true)
    }
}
