//! Own holder status confirmations alongside the actual generation futures.
//!
//! The stage-aware owner must also drive generation and deliver the status
//! sink in executor order. Creating this coordinator does not establish that
//! a saved chunk, its light engine, or its entity storage is ready.

use super::*;
use crate::{
    chunk_visibility::{
        FullStatusConfirmation, FutureObservation, HolderStatus, HolderStatusCallbacks,
        StatusConfirmation,
    },
    ticking_preparation::AccessibleConfirmationLinks,
};

#[derive(Default)]
pub(super) struct TrackedHolderStatus {
    state: HolderStatus,
    accessible: Option<AccessibleRequestId>,
}

impl TrackedHolderStatus {
    pub(super) fn is_inaccessible(&self) -> bool {
        self.state.applied() == FullChunkStatus::Inaccessible && self.accessible.is_none()
    }
}

pub(super) struct HolderStatusTracking {
    confirmations: AccessibleConfirmationLinks,
    next_accessible: u64,
    retired_accessible: BTreeMap<AccessibleRequestId, ChunkPos>,
    failed: bool,
}

/// A distance-update driver that delivers demotions synchronously, before the
/// next holder update. Successful promotions remain on the shared executor.
pub struct HolderStatusDriver<'a, F> {
    holders: &'a mut LoadingHolders,
    notify: &'a mut F,
    priorities: Option<&'a mut dyn HolderPrioritySink>,
}

impl LoadingHolders {
    /// Create a coordinator whose holders own real status confirmations.
    /// Its owner must drive staged generation and status notifications; the
    /// legacy FULL-only reader cannot supply intermediate stage history.
    pub fn new_with_status_tracking() -> Result<Self> {
        let mut holders = Self::new()?;
        holders.status_tracking = Some(HolderStatusTracking {
            confirmations: AccessibleConfirmationLinks::new(&holders.preparations)?,
            next_accessible: 0,
            retired_accessible: BTreeMap::new(),
            failed: false,
        });
        Ok(holders)
    }

    /// Bind a synchronous entity-manager sink while distance updates run.
    pub fn status_driver<'a, F>(
        &'a mut self,
        notify: &'a mut F,
    ) -> Result<HolderStatusDriver<'a, F>>
    where
        F: FnMut(ChunkPos, FullChunkStatus) -> Result<()>,
    {
        self.check_status_tracking()?;
        ensure!(
            self.status_tracking.is_some(),
            "holder status tracking is not enabled"
        );
        ensure!(
            self.priority_tracking.is_none(),
            "holder priority dispatchers must receive level changes"
        );
        Ok(HolderStatusDriver {
            holders: self,
            notify,
            priorities: None,
        })
    }

    /// Also enqueue each holder's level change to both task dispatchers after
    /// its status futures and synchronous demotion have been handled.
    pub fn status_driver_with_priorities<'a, F, T>(
        &'a mut self,
        notify: &'a mut F,
        priorities: &'a mut HolderTaskDispatchers<T>,
    ) -> Result<HolderStatusDriver<'a, F>>
    where
        F: FnMut(ChunkPos, FullChunkStatus) -> Result<()>,
    {
        priorities.validate(self)?;
        Ok(HolderStatusDriver {
            holders: self,
            notify,
            priorities: Some(priorities),
        })
    }

    pub(super) fn check_status_tracking(&self) -> Result<()> {
        ensure!(
            self.status_tracking
                .as_ref()
                .is_none_or(|tracking| !tracking.failed),
            "holder status tracking has failed"
        );
        Ok(())
    }

    pub(crate) fn fail_status_tracking(&mut self) {
        if let Some(tracking) = &mut self.status_tracking {
            tracking.failed = true;
        }
    }

    /// Deliver only the status at the executor head. An already queued event
    /// is applied even after its holder is demoted or replaced.
    pub fn dispatch_status_notification<F>(&mut self, notify: &mut F) -> Result<bool>
    where
        F: FnMut(ChunkPos, FullChunkStatus) -> Result<()>,
    {
        self.check_status_tracking()?;
        let tracking = self
            .status_tracking
            .as_ref()
            .context("holder status tracking is not enabled")?;
        let Some(TickingExecutorEvent::AccessibleStatus(listener)) = self.peek_executor_event()
        else {
            return Ok(false);
        };
        ensure!(
            tracking.confirmations.contains_listener(listener),
            "status event belongs to another registry"
        );
        let result = (|| {
            ensure!(
                self.preparations.next_executor_event()
                    == Some(TickingExecutorEvent::AccessibleStatus(listener)),
                "status event changed"
            );
            let notification = self
                .status_tracking
                .as_mut()
                .expect("tracking is enabled")
                .confirmations
                .take_queued(&self.preparations, listener)?;
            if let Some(status) = self
                .holders
                .get_mut(&notification.position())
                .and_then(|holder| holder.status.as_mut())
            {
                notification.acknowledge(&mut status.state)?;
            }
            notify(notification.position(), notification.status())?;
            Ok(true)
        })();
        if result.is_err() {
            self.fail_status_tracking();
        }
        result
    }

    fn update_status_futures<F>(&mut self, identity: HolderIdentity, notify: &mut F) -> Result<()>
    where
        F: FnMut(ChunkPos, FullChunkStatus) -> Result<()>,
    {
        self.check_status_tracking()?;
        let position = self.position(identity)?;
        self.required_full_dirty = true;
        self.ticking_ready_dirty = true;
        let holder = self.holders.get_mut(&position).expect("holder was checked");
        let level = holder.level;
        let mut tracked = holder.status.take().context("holder status is missing")?;
        let TrackedHolderStatus { state, accessible } = tracked.as_mut();
        let result = state.update(
            i32::from(level),
            &mut StatusCallbacks {
                holders: self,
                position,
                accessible,
                notify,
            },
        );
        self.holders
            .get_mut(&position)
            .expect("holder cannot be removed by its sink")
            .status = Some(tracked);
        if result.is_err() {
            self.fail_status_tracking();
        }
        result
    }

    pub(super) fn reap_retired_accessible(&mut self) -> bool {
        let Some(tracking) = &mut self.status_tracking else {
            return false;
        };
        let before = tracking.retired_accessible.len();
        tracking.retired_accessible.retain(|id, _| {
            !matches!(
                self.preparations.retire_accessible(*id),
                Ok(true) | Ok(false)
            )
        });
        before != tracking.retired_accessible.len()
    }

    pub(super) fn has_retired_accessible_at(&self, position: ChunkPos) -> bool {
        self.status_tracking.as_ref().is_some_and(|tracking| {
            tracking
                .retired_accessible
                .values()
                .any(|&candidate| candidate == position)
        })
    }

    pub(super) fn update_block_future(&mut self, position: ChunkPos) -> Result<()> {
        let needed = self.holders[&position].block.needs_new_ticking_request();
        let futures = if needed {
            self.full_futures(ticking_dependencies(position))?
        } else {
            BTreeMap::new()
        };
        let id = if needed {
            let id = self.next_block;
            self.next_block = self
                .next_block
                .checked_add(1)
                .context("block request exhausted")?;
            Some(TickingRequestId(id))
        } else {
            None
        };
        let transition = self
            .holders
            .get_mut(&position)
            .expect("scheduled holder")
            .block
            .update(&mut self.preparations, id, |neighbor| {
                futures.get(&neighbor).copied()
            })?;
        if let TickingHolderTransition::Demoted { previous, .. } = transition {
            self.retired_blocks.insert(previous, position);
        }
        Ok(())
    }

    pub(super) fn update_entity_future(&mut self, position: ChunkPos) -> Result<()> {
        let needed = self.holders[&position].entity.needs_new_entity_request();
        let futures = if needed {
            self.full_futures(entity_ticking_dependencies(position))?
        } else {
            BTreeMap::new()
        };
        let id = if needed {
            let id = self.next_entity;
            self.next_entity = self
                .next_entity
                .checked_add(1)
                .context("entity request exhausted")?;
            Some(EntityRequestId(id))
        } else {
            None
        };
        let transition = self
            .holders
            .get_mut(&position)
            .expect("scheduled holder")
            .entity
            .update(&mut self.preparations, id, |neighbor| {
                futures.get(&neighbor).copied()
            })?;
        if let EntityTickingTransition::Demoted { previous, .. } = transition {
            self.retired_entities.insert(previous, position);
        }
        Ok(())
    }
}

impl<F> DistanceUpdateDriver for HolderStatusDriver<'_, F>
where
    F: FnMut(ChunkPos, FullChunkStatus) -> Result<()>,
{
    fn identity(&self) -> &DistanceDriverIdentity {
        &self.holders.identity
    }
    fn schedule(&mut self, change: LoadingLevelChange) -> Result<Option<HolderIdentity>> {
        self.holders.check_status_tracking()?;
        self.holders.schedule(change)
    }
    fn update_highest_allowed_status(&mut self, identity: HolderIdentity) -> Result<()> {
        self.holders.check_status_tracking()?;
        self.holders.update_highest_allowed_status(identity)
    }
    fn update_futures(&mut self, identity: HolderIdentity) -> Result<()> {
        self.holders.update_status_futures(identity, self.notify)?;
        let Some(priorities) = &mut self.priorities else {
            return Ok(());
        };
        let position = self.holders.position(identity)?;
        let holder = &self.holders.holders[&position];
        let result = priorities.level_change(position, Arc::clone(&holder.levels), holder.level);
        if result.is_err() {
            self.holders.fail_status_tracking();
        }
        result
    }
    fn register_player_loading_release(&mut self, token: PlayerLoadingRelease) -> Result<()> {
        self.holders.check_status_tracking()?;
        self.holders.register_player_loading_release(token)
    }
}

enum StatusFuture {
    Accessible(AccessibleRequestId),
    Ticking(TickingStatusFuture),
}

struct StatusCallbacks<'a, F> {
    holders: &'a mut LoadingHolders,
    position: ChunkPos,
    accessible: &'a mut Option<AccessibleRequestId>,
    notify: &'a mut F,
}

impl<F> HolderStatusCallbacks for StatusCallbacks<'_, F>
where
    F: FnMut(ChunkPos, FullChunkStatus) -> Result<()>,
{
    type Future = StatusFuture;

    fn prepare_future(&mut self, status: FullChunkStatus) -> Result<StatusFuture> {
        match status {
            FullChunkStatus::Full => {
                ensure!(
                    self.accessible.is_none(),
                    "holder already has an accessible future"
                );
                let id = loop {
                    let tracking = self
                        .holders
                        .status_tracking
                        .as_mut()
                        .expect("tracking is enabled");
                    let id = AccessibleRequestId(tracking.next_accessible);
                    tracking.next_accessible = tracking
                        .next_accessible
                        .checked_add(1)
                        .context("accessible request exhausted")?;
                    if self.holders.preparations.accessible_state(id).is_none() {
                        break id;
                    }
                };
                self.holders.start_accessible(id, self.position)?;
                *self.accessible = Some(id);
                Ok(StatusFuture::Accessible(id))
            }
            FullChunkStatus::BlockTicking => {
                self.holders.update_block_future(self.position)?;
                Ok(StatusFuture::Ticking(
                    self.holders
                        .ticking_status_future(self.position, status)?
                        .context("holder block future is missing")?,
                ))
            }
            FullChunkStatus::EntityTicking => {
                self.holders.update_entity_future(self.position)?;
                Ok(StatusFuture::Ticking(
                    self.holders
                        .ticking_status_future(self.position, status)?
                        .context("holder entity future is missing")?,
                ))
            }
            FullChunkStatus::Inaccessible => anyhow::bail!("inaccessible status has no future"),
        }
    }

    fn subscribe(
        &mut self,
        future: StatusFuture,
        confirmation: StatusConfirmation,
    ) -> Result<FutureObservation> {
        let tracking = self
            .holders
            .status_tracking
            .as_mut()
            .expect("tracking is enabled");
        match future {
            StatusFuture::Accessible(id) => tracking.confirmations.subscribe(
                &mut self.holders.preparations,
                id,
                self.position,
                FullStatusConfirmation::try_from(confirmation)?,
            ),
            StatusFuture::Ticking(future) => tracking.confirmations.subscribe_ticking(
                &mut self.holders.preparations,
                future,
                self.position,
                confirmation,
            ),
        }
    }

    fn cancel_confirmation(
        &mut self,
        _: FullChunkStatus,
        confirmation: &StatusConfirmation,
    ) -> Result<()> {
        self.holders
            .status_tracking
            .as_mut()
            .expect("tracking is enabled")
            .confirmations
            .cancel(&mut self.holders.preparations, confirmation)?;
        Ok(())
    }

    fn demote_future(&mut self, status: FullChunkStatus) -> Result<()> {
        match status {
            FullChunkStatus::Full => {
                let id = self
                    .accessible
                    .take()
                    .context("holder accessible future is missing")?;
                self.holders.preparations.cancel_accessible(id)?;
                ensure!(
                    self.holders
                        .status_tracking
                        .as_mut()
                        .expect("tracking is enabled")
                        .retired_accessible
                        .insert(id, self.position)
                        .is_none(),
                    "accessible future is already retired"
                );
            }
            FullChunkStatus::BlockTicking => self.holders.update_block_future(self.position)?,
            FullChunkStatus::EntityTicking => self.holders.update_entity_future(self.position)?,
            FullChunkStatus::Inaccessible => anyhow::bail!("inaccessible status has no future"),
        }
        Ok(())
    }

    fn enqueue_notification(&mut self, _: FullChunkStatus) -> Result<()> {
        anyhow::bail!("holder status must be queued by its source future")
    }

    fn notify_immediately(&mut self, status: FullChunkStatus) -> Result<()> {
        (self.notify)(self.position, status)
    }
}
