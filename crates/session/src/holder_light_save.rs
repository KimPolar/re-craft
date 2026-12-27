//! Nonblocking preparation of unchanged saved-holder light for a partial save.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

use anyhow::Result;

use crate::{
    loaded::{FrozenPartialSave, LoadedSession},
    loading_holders::{HolderLightExecutor, HolderTaskDispatchers, LoadingHolders},
    saved_generation_worker::SavedGenerationWorker,
};

/// All components whose state must stay fixed while the light proof is built.
/// This is not proof of complete gameplay-save coverage.
#[must_use]
pub struct HolderLightSaveInputs<T> {
    session: LoadedSession,
    worker: SavedGenerationWorker,
    holders: LoadingHolders,
    dispatchers: HolderTaskDispatchers<T>,
    executor: HolderLightExecutor,
}

impl<T> HolderLightSaveInputs<T> {
    pub fn new(
        session: LoadedSession,
        worker: SavedGenerationWorker,
        holders: LoadingHolders,
        dispatchers: HolderTaskDispatchers<T>,
        executor: HolderLightExecutor,
    ) -> Self {
        Self {
            session,
            worker,
            holders,
            dispatchers,
            executor,
        }
    }

    /// Return to live play without retaining a prepared save proof.
    pub fn into_parts(
        mut self,
    ) -> (
        LoadedSession,
        SavedGenerationWorker,
        LoadingHolders,
        HolderTaskDispatchers<T>,
        HolderLightExecutor,
    ) {
        self.session.clear_prepared_unchanged_holder_light();
        (
            self.session,
            self.worker,
            self.holders,
            self.dispatchers,
            self.executor,
        )
    }

    fn prepare(&mut self) -> Result<()> {
        self.session.prepare_unchanged_saved_holder_light(
            &self.worker,
            &self.holders,
            &self.dispatchers,
            &self.executor,
        )
    }
}

/// Components returned alongside a successfully frozen session.
pub struct HolderLightSaveResources<T> {
    worker: SavedGenerationWorker,
    holders: LoadingHolders,
    dispatchers: HolderTaskDispatchers<T>,
    executor: HolderLightExecutor,
}

impl<T> HolderLightSaveResources<T> {
    pub fn into_parts(
        self,
    ) -> (
        SavedGenerationWorker,
        LoadingHolders,
        HolderTaskDispatchers<T>,
        HolderLightExecutor,
    ) {
        (self.worker, self.holders, self.dispatchers, self.executor)
    }
}

/// A failed start or freeze returns every component needed to resume play.
pub struct HolderLightSaveError<T> {
    inputs: Box<HolderLightSaveInputs<T>>,
    error: anyhow::Error,
}

impl<T> HolderLightSaveError<T> {
    pub fn into_parts(self) -> (HolderLightSaveInputs<T>, anyhow::Error) {
        (*self.inputs, self.error)
    }
}

impl<T> std::fmt::Debug for HolderLightSaveError<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HolderLightSaveError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// A completed proof keeps the session and its light components unavailable
/// until the caller freezes or cancels it. It does not authorize a world write.
#[must_use]
pub struct PreparedHolderLightSave<T> {
    inputs: HolderLightSaveInputs<T>,
}

impl<T> PreparedHolderLightSave<T> {
    pub fn cancel(mut self) -> HolderLightSaveInputs<T> {
        self.inputs.session.clear_prepared_unchanged_holder_light();
        self.inputs
    }

    /// The final freeze still scans session save inputs. Run it away from a
    /// window thread when that scan may be large.
    pub fn freeze(
        self,
    ) -> std::result::Result<
        (FrozenPartialSave, HolderLightSaveResources<T>),
        HolderLightSaveError<T>,
    > {
        let HolderLightSaveInputs {
            session,
            worker,
            holders,
            dispatchers,
            executor,
        } = self.inputs;
        match session.freeze_partial_save() {
            Ok(frozen) => Ok((
                frozen,
                HolderLightSaveResources {
                    worker,
                    holders,
                    dispatchers,
                    executor,
                },
            )),
            Err(failure) => {
                let (mut session, error) = failure.into_parts();
                session.clear_prepared_unchanged_holder_light();
                Err(HolderLightSaveError {
                    inputs: Box::new(HolderLightSaveInputs::new(
                        session,
                        worker,
                        holders,
                        dispatchers,
                        executor,
                    )),
                    error,
                })
            }
        }
    }
}

/// The proof is encoded on a worker while it owns the live session and light
/// components. Continue polling after cancellation to recover those inputs.
#[must_use]
pub struct HolderLightSaveWorker<T> {
    inputs: Arc<Mutex<Option<HolderLightSaveInputs<T>>>>,
    result: Receiver<Result<()>>,
    cancelled: Arc<AtomicBool>,
}

#[must_use]
pub enum HolderLightSavePoll<T> {
    Pending(HolderLightSaveWorker<T>),
    Prepared(PreparedHolderLightSave<T>),
    Cancelled(HolderLightSaveInputs<T>),
    Failed(HolderLightSaveError<T>),
}

impl<T: Send + 'static> HolderLightSaveWorker<T> {
    pub fn start(
        inputs: HolderLightSaveInputs<T>,
    ) -> std::result::Result<Self, HolderLightSaveError<T>> {
        Self::start_inner(inputs, HolderLightSaveInputs::prepare)
    }

    fn start_inner(
        inputs: HolderLightSaveInputs<T>,
        work: impl FnOnce(&mut HolderLightSaveInputs<T>) -> Result<()> + Send + 'static,
    ) -> std::result::Result<Self, HolderLightSaveError<T>> {
        let inputs = Arc::new(Mutex::new(Some(inputs)));
        let worker_inputs = Arc::clone(&inputs);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (send, result) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("minecraft-holder-light-save".into())
            .spawn(move || {
                let mut locked = worker_inputs
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let result = if worker_cancelled.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    work(locked.as_mut().expect("worker owns save inputs"))
                };
                drop(locked);
                let _ = send.send(result);
            });
        if let Err(error) = thread {
            let mut inputs = inputs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("failed worker retained save inputs");
            inputs.session.clear_prepared_unchanged_holder_light();
            return Err(HolderLightSaveError {
                inputs: Box::new(inputs),
                error: error.into(),
            });
        }
        Ok(Self {
            inputs,
            result,
            cancelled,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Never wait for the proof computation. Failure and cancellation both
    /// return all inputs and discard any proof prepared by the worker.
    pub fn poll(self) -> HolderLightSavePoll<T> {
        let result = match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                "holder light save worker stopped unexpectedly"
            ))),
        };
        let Some(result) = result else {
            return HolderLightSavePoll::Pending(self);
        };
        let mut inputs = self
            .inputs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .expect("completed worker retained save inputs");
        match result {
            Err(error) => {
                inputs.session.clear_prepared_unchanged_holder_light();
                HolderLightSavePoll::Failed(HolderLightSaveError {
                    inputs: Box::new(inputs),
                    error,
                })
            }
            Ok(()) if self.cancelled.load(Ordering::Acquire) => {
                inputs.session.clear_prepared_unchanged_holder_light();
                HolderLightSavePoll::Cancelled(inputs)
            }
            Ok(()) => HolderLightSavePoll::Prepared(PreparedHolderLightSave { inputs }),
        }
    }

    #[cfg(test)]
    pub(crate) fn start_with_test_hook(
        inputs: HolderLightSaveInputs<T>,
        hook: impl FnOnce() + Send + 'static,
    ) -> std::result::Result<Self, HolderLightSaveError<T>> {
        Self::start_inner(inputs, move |inputs| {
            inputs.prepare()?;
            hook();
            Ok(())
        })
    }
}

impl<T> Drop for HolderLightSaveWorker<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}
