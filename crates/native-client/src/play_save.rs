//! Nonblocking save and recovery of a live world when leaving play.

use std::{sync::mpsc, thread};

use anyhow::Context;
use native_persistence::{
    save::{WorldSaveRecovery, WorldSessionGuard},
    world::WorldDataPackSnapshot,
};
use native_session::{
    loaded::{FrozenPartialSave, LoadedSession},
    save_capture::SaveWriteWorkerStopped,
    save_flow::{PartialSaveFlow, SaveFlowOutcome, SaveFlowPhase, SaveFlowPoll},
};

use crate::world_save::{WorldSaveContext, WorldSaveStartError};

enum State {
    Saving(PartialSaveFlow),
    Recovering {
        frozen: FrozenPartialSave,
        original_error: String,
        maybe_committed: bool,
        result: mpsc::Receiver<RecoveryOutcome>,
    },
    RecoveryBlocked {
        frozen: FrozenPartialSave,
        original_error: String,
        recovery_error: String,
        maybe_committed: bool,
    },
}

enum RecoveryOutcome {
    Committed,
    NotCommitted(anyhow::Result<WorldDataPackSnapshot>),
    Indeterminate,
    Failed(anyhow::Error),
}

/// Owns the frozen session until a write, rollback or explicit discard ends.
#[must_use]
pub(crate) struct PlaySave {
    guard: WorldSessionGuard,
    state: State,
}

#[must_use]
pub(crate) enum PlaySavePoll {
    Pending(PlaySave),
    Saved(Option<native_persistence::save::WorldSaveResult>),
    Failed {
        session: LoadedSession,
        error: String,
    },
}

impl PlaySave {
    pub fn start(
        context: &WorldSaveContext,
        session: LoadedSession,
        timestamp: u32,
    ) -> std::result::Result<Self, WorldSaveStartError> {
        let flow = context.start(session, timestamp)?;
        Ok(Self {
            guard: context.recovery_guard(),
            state: State::Saving(flow),
        })
    }

    pub fn recovery_error(&self) -> Option<&str> {
        match &self.state {
            State::RecoveryBlocked { recovery_error, .. } => Some(recovery_error),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn cancel(&mut self) -> bool {
        match &mut self.state {
            State::Saving(flow) => flow.cancel(),
            _ => false,
        }
    }

    #[cfg(test)]
    pub fn recover_for_test(
        guard: WorldSessionGuard,
        frozen: FrozenPartialSave,
        maybe_committed: bool,
    ) -> Self {
        let state = start_recovery(&guard, frozen, "test write failure".into(), maybe_committed);
        Self { guard, state }
    }

    /// Retry only a failed recovery. An in-flight save or recovery must be
    /// polled to completion and cannot be abandoned by this method.
    pub fn retry_recovery(self) -> Self {
        let Self { guard, state } = self;
        let state = match state {
            State::RecoveryBlocked {
                frozen,
                original_error,
                maybe_committed,
                ..
            } => start_recovery(&guard, frozen, original_error, maybe_committed),
            state => state,
        };
        Self { guard, state }
    }

    /// Explicitly discard a frozen session only after recovery has stopped.
    /// The on-disk transaction marker remains available on the next open.
    pub fn discard_blocked_recovery(self) -> std::result::Result<(), Self> {
        let Self { guard, state } = self;
        match state {
            State::RecoveryBlocked { frozen, .. } => {
                crate::generation_staging::discard_async(frozen);
                Ok(())
            }
            state => Err(Self { guard, state }),
        }
    }

    pub fn poll(self) -> PlaySavePoll {
        let Self { guard, state } = self;
        match state {
            State::Saving(flow) => {
                let writing = flow.phase() == SaveFlowPhase::Writing;
                match flow.poll() {
                    SaveFlowPoll::Pending(flow) => PlaySavePoll::Pending(Self {
                        guard,
                        state: State::Saving(flow),
                    }),
                    SaveFlowPoll::Ready { frozen, result } => match result {
                        Ok(SaveFlowOutcome::Saved(result)) => {
                            crate::generation_staging::discard_async(frozen);
                            PlaySavePoll::Saved(Some(result))
                        }
                        Ok(SaveFlowOutcome::Cancelled) => PlaySavePoll::Failed {
                            session: frozen.resume(),
                            error: "Save was cancelled".into(),
                        },
                        Ok(SaveFlowOutcome::UnsettledLighting { .. }) => PlaySavePoll::Failed {
                            session: frozen.resume(),
                            error: "World lighting is not ready to save".into(),
                        },
                        Err(error) if writing => {
                            let maybe_committed = error.is::<SaveWriteWorkerStopped>();
                            PlaySavePoll::Pending(Self {
                                state: start_recovery(
                                    &guard,
                                    frozen,
                                    format!("{error:#}"),
                                    maybe_committed,
                                ),
                                guard,
                            })
                        }
                        Err(error) => PlaySavePoll::Failed {
                            session: frozen.resume(),
                            error: format!("{error:#}"),
                        },
                    },
                }
            }
            State::Recovering {
                frozen,
                original_error,
                maybe_committed,
                result,
            } => match result.try_recv() {
                Err(mpsc::TryRecvError::Empty) => PlaySavePoll::Pending(Self {
                    guard,
                    state: State::Recovering {
                        frozen,
                        original_error,
                        maybe_committed,
                        result,
                    },
                }),
                Ok(RecoveryOutcome::Committed) => {
                    crate::generation_staging::discard_async(frozen);
                    PlaySavePoll::Saved(None)
                }
                Ok(RecoveryOutcome::NotCommitted(Ok(packs))) => {
                    let mut frozen = frozen;
                    match frozen.rebind_world_data_packs(packs) {
                        Ok(()) => PlaySavePoll::Failed {
                            session: frozen.resume(),
                            error: original_error,
                        },
                        Err(error) => PlaySavePoll::Pending(Self {
                            guard,
                            state: State::RecoveryBlocked {
                                frozen,
                                original_error,
                                recovery_error: format!("{error:#}"),
                                maybe_committed: false,
                            },
                        }),
                    }
                }
                failure => {
                    let (recovery_error, maybe_committed) = match failure {
                        Ok(RecoveryOutcome::NotCommitted(Err(error))) => {
                            (format!("{error:#}"), false)
                        }
                        Ok(RecoveryOutcome::Indeterminate) => (
                            "The interrupted writer did not report whether it committed; the world must be checked before this session can resume".into(),
                            true,
                        ),
                        Ok(RecoveryOutcome::Failed(error)) => (format!("{error:#}"), maybe_committed),
                        Err(mpsc::TryRecvError::Disconnected) => ("Recovery worker stopped".into(), true),
                        _ => unreachable!("other recovery outcomes were handled"),
                    };
                    PlaySavePoll::Pending(Self {
                        guard,
                        state: State::RecoveryBlocked {
                            frozen,
                            original_error,
                            recovery_error,
                            maybe_committed,
                        },
                    })
                }
            },
            state @ State::RecoveryBlocked { .. } => PlaySavePoll::Pending(Self { guard, state }),
        }
    }
}

fn start_recovery(
    guard: &WorldSessionGuard,
    frozen: FrozenPartialSave,
    original_error: String,
    maybe_committed: bool,
) -> State {
    let (sender, result) = mpsc::sync_channel(1);
    let guard = guard.clone();
    let packs = frozen.world_data_packs();
    match thread::Builder::new()
        .name("world-save-recovery".into())
        .spawn(move || {
            let recovered = match guard.recover_interrupted() {
                Ok(WorldSaveRecovery::Committed) => RecoveryOutcome::Committed,
                Ok(WorldSaveRecovery::NoPending) if maybe_committed => {
                    RecoveryOutcome::Indeterminate
                }
                Ok(WorldSaveRecovery::NoPending | WorldSaveRecovery::RolledBack) => {
                    RecoveryOutcome::NotCommitted(
                        packs
                            .context("session has no captured world data packs")
                            .and_then(|packs| packs.revalidate(&guard)),
                    )
                }
                Err(error) => RecoveryOutcome::Failed(error),
            };
            let _ = sender.send(recovered);
        }) {
        Ok(_) => State::Recovering {
            frozen,
            original_error,
            maybe_committed,
            result,
        },
        Err(error) => State::RecoveryBlocked {
            frozen,
            original_error,
            recovery_error: format!("cannot start recovery: {error}"),
            maybe_committed,
        },
    }
}
