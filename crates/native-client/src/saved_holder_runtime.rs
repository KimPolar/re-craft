//! Drive saved-world holders from the same player and executor as gameplay.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use native_persistence::save::WorldIoBusy;
use native_session::{
    GameSession,
    distance_updates::DistanceUpdates,
    loaded::LoadedSession,
    loading_holders::LoadingHolders,
    ticking_preparation::{TickingExecutorEvent, TickingPreparation, TickingRequestId},
};

use crate::{
    chunk_stream::ChunkStreamer,
    saved_full_stream::SavedFullStream,
    saved_ticking_worker::{PreparedSavedTicking, SavedTickingRequest, SavedTickingWorker},
};

const MAX_EXECUTOR_STEPS: usize = 64;
const MAX_UNAVAILABLE: usize = 4096;
const MAX_UNAVAILABLE_CHECKS: usize = 32;
const MAX_TICKS_PER_FRAME: usize = 5;

struct RunningTicking {
    id: TickingRequestId,
    fork: TickingPreparation,
    worker: Option<SavedTickingWorker>,
    prepared: Option<PreparedSavedTicking>,
}

pub(crate) struct SavedHolderRuntime {
    holders: LoadingHolders,
    updates: DistanceUpdates,
    stream: SavedFullStream,
    request: SavedTickingRequest,
    running: Option<RunningTicking>,
    deferred_elapsed: Duration,
}

impl SavedHolderRuntime {
    #[cfg(test)]
    pub fn block_state(
        &self,
        position: native_world::loaded::ChunkPos,
    ) -> Result<native_session::ticking_preparation::TickingFutureState> {
        self.holders.block_state(position)
    }

    #[cfg(test)]
    pub fn running_position(&self) -> Option<native_world::loaded::ChunkPos> {
        self.running.as_ref().map(|running| running.fork.center())
    }

    #[cfg(test)]
    pub fn is_unavailable(&self, position: native_world::loaded::ChunkPos) -> bool {
        self.stream
            .unavailable_positions()
            .any(|pending| pending == position)
    }

    #[cfg(test)]
    pub fn generation_parts(&mut self) -> (&mut SavedFullStream, &mut LoadingHolders) {
        (&mut self.stream, &mut self.holders)
    }

    pub fn start(session: &LoadedSession, request: SavedTickingRequest) -> Result<Self> {
        let holders = LoadingHolders::new()?;
        let stream = SavedFullStream::start(
            request.world_dir.clone(),
            request.dimension.clone(),
            request.world_session.clone(),
            session,
            &holders,
        )?;
        Ok(Self {
            holders,
            updates: DistanceUpdates::default(),
            stream,
            request,
            running: None,
            deferred_elapsed: Duration::ZERO,
        })
    }

    /// Preserve the holder coordinator, but replace disk reads invalidated by
    /// a failed save. Any background callback is restarted at the same slot.
    pub fn reopen_after_recovery(&mut self, session: &LoadedSession) -> Result<()> {
        if self.stream.is_current() {
            return Ok(());
        }
        let stream = SavedFullStream::start(
            self.request.world_dir.clone(),
            self.request.dimension.clone(),
            self.request.world_session.clone(),
            session,
            &self.holders,
        )?;
        self.stream.return_pending(&mut self.holders)?;
        self.stream = stream;
        if let Some(running) = &mut self.running {
            // Dropping the worker cancels it; a result from the old epoch may
            // never be attached, even if it completes after recovery.
            drop(running.worker.take());
            if let Some(prepared) = running.prepared.take() {
                crate::generation_staging::discard_async(prepared);
            }
        }
        Ok(())
    }

    fn request_at_current_tick(&self, session: &LoadedSession) -> SavedTickingRequest {
        let mut request = self.request.clone();
        let (water_source_conversion, lava_rules) = session.saved_ticking_rules();
        request.water_source_conversion = water_source_conversion;
        request.lava_rules = lava_rules;
        request
    }

    /// Advance at most one fixed tick at a time, giving holder callbacks their
    /// executor position between ticks. A running background callback pauses
    /// simulation, while the application's event and render loop continues.
    pub fn update(
        &mut self,
        session: &mut LoadedSession,
        streamer: &mut ChunkStreamer,
        elapsed: Duration,
    ) -> Result<()> {
        self.deferred_elapsed = self.deferred_elapsed.saturating_add(elapsed);
        for _ in 0..MAX_TICKS_PER_FRAME {
            if !self.service(session, streamer)? {
                return Ok(());
            }
            let before = session.snapshot().tick;
            session.update_at_most_one_tick(std::mem::take(&mut self.deferred_elapsed));
            if session.snapshot().tick == before {
                break;
            }
        }
        self.service(session, streamer)?;
        Ok(())
    }

    /// Returns false while a callback occupies the simulation executor.
    fn service(
        &mut self,
        session: &mut LoadedSession,
        streamer: &mut ChunkStreamer,
    ) -> Result<bool> {
        self.service_with_limit(session, streamer, MAX_EXECUTOR_STEPS)
    }

    /// Keep the simulation at the current tick until the executor is idle,
    /// even when processing yields after reaching the per-frame work limit.
    pub(crate) fn service_with_limit(
        &mut self,
        session: &mut LoadedSession,
        streamer: &mut ChunkStreamer,
        max_steps: usize,
    ) -> Result<bool> {
        if !self.finish_running(session)? {
            return Ok(false);
        }
        if !self.service_stream(session, streamer)? {
            return Ok(false);
        }
        self.stream
            .retire_deferred(&mut self.holders, MAX_UNAVAILABLE_CHECKS)?;
        let mut need_distance = true;
        let mut settled = false;
        for _ in 0..max_steps {
            if let Some(event) = self.holders.peek_executor_event() {
                match event {
                    TickingExecutorEvent::StructureLoad(id) => {
                        session.dispatch_saved_structure_load(&mut self.holders, id)?;
                    }
                    TickingExecutorEvent::AccessibleStatus(_) => {
                        anyhow::bail!("accessible holder status is not connected to this session");
                    }
                    TickingExecutorEvent::EntityListener { listener, state } => {
                        ensure!(
                            self.holders.next_executor_event() == Some(event),
                            "holder event changed"
                        );
                        session.deliver_player_loading_entity_event(
                            &mut self.holders,
                            listener,
                            state,
                        )?;
                    }
                    TickingExecutorEvent::BlockQueued(expected) => {
                        ensure!(
                            self.holders.preparations_mut().next_queued_id() == Some(expected),
                            "holder callback order changed"
                        );
                        match self.holders.preparations_mut().dispatch_next(|callback| {
                            session.dispatch_simple_saved_ticking(callback)
                        }) {
                            Ok(Some((actual, true))) => {
                                ensure!(actual == expected, "holder callback order changed");
                                ensure!(
                                    self.holders.next_executor_event() == Some(event),
                                    "holder event changed"
                                );
                            }
                            Ok(Some((actual, false))) => {
                                ensure!(actual == expected, "holder callback order changed");
                                if !self.start_callback(session, event, expected)? {
                                    return Ok(false);
                                }
                            }
                            Ok(None) => anyhow::bail!("holder event has no callback"),
                            Err(error) if error.is::<WorldIoBusy>() => return Ok(false),
                            Err(error) => self.fail_queued(event, error)?,
                        }
                    }
                }
                continue;
            }
            if need_distance {
                need_distance =
                    session.update_player_loading_holders(&mut self.updates, &mut self.holders)?;
                if need_distance {
                    continue;
                }
            }
            if session.step_player_loading_dispatcher()? {
                continue;
            }
            if session.step_player_loading_main()? {
                need_distance = true;
                continue;
            }
            settled = true;
            break;
        }
        self.holders.reap_retired();
        let ready = self.service_stream(session, streamer)?;
        let ready =
            ready && settled && !need_distance && self.holders.peek_executor_event().is_none();
        if ready {
            session.synchronize_holder_ticking(&mut self.holders)?;
        }
        Ok(ready)
    }

    fn service_stream(
        &mut self,
        session: &mut LoadedSession,
        streamer: &mut ChunkStreamer,
    ) -> Result<bool> {
        match self.stream.service(&mut self.holders, streamer, session) {
            Ok(_) => {}
            Err(error) if error.is::<WorldIoBusy>() => return Ok(false),
            Err(error) => return Err(error),
        }
        self.stream.defer_unavailable(MAX_UNAVAILABLE);
        Ok(true)
    }

    /// `true` means the queued event was consumed; `false` means either a
    /// worker owns its slot or a temporary I/O lease must be retried.
    fn start_callback(
        &mut self,
        session: &LoadedSession,
        event: TickingExecutorEvent,
        expected: TickingRequestId,
    ) -> Result<bool> {
        let (id, fork) = self
            .holders
            .preparations_mut()
            .fork_next_background()?
            .context("holder callback is not ready")?;
        ensure!(id == expected, "holder callback order changed");
        let worker = match SavedTickingWorker::start(
            &fork,
            session,
            self.request_at_current_tick(session),
        ) {
            Ok(worker) => worker,
            Err(error) if error.is::<WorldIoBusy>() => return Ok(false),
            Err(error) => {
                self.fail_queued(event, error)?;
                return Ok(true);
            }
        };
        ensure!(
            self.holders.next_executor_event() == Some(event),
            "holder event changed"
        );
        ensure!(
            self.holders
                .preparations_mut()
                .begin_next_background(&fork)?
                == Some(id),
            "holder callback could not be reserved"
        );
        self.running = Some(RunningTicking {
            id,
            fork,
            worker: Some(worker),
            prepared: None,
        });
        Ok(false)
    }

    fn finish_running(&mut self, session: &mut LoadedSession) -> Result<bool> {
        let Some(mut running) = self.running.take() else {
            return Ok(true);
        };
        ensure!(
            self.holders.preparations_mut().running_id() == Some(running.id),
            "running holder callback changed"
        );
        if let Some(worker) = &mut running.worker {
            match worker.try_result() {
                Ok(None) => {
                    self.running = Some(running);
                    return Ok(false);
                }
                Ok(Some(prepared)) => {
                    running.worker = None;
                    running.prepared = Some(prepared);
                }
                Err(error) if error.is::<WorldIoBusy>() => running.worker = None,
                Err(error) => {
                    self.fail_running(running.id, error)?;
                    return Ok(true);
                }
            }
        }
        if running.worker.is_none() && running.prepared.is_none() {
            match SavedTickingWorker::start(
                &running.fork,
                session,
                self.request_at_current_tick(session),
            ) {
                Ok(worker) => running.worker = Some(worker),
                Err(error) if error.is::<WorldIoBusy>() => {}
                Err(error) => {
                    self.fail_running(running.id, error)?;
                    return Ok(true);
                }
            }
            self.running = Some(running);
            return Ok(false);
        }
        let prepared = running.prepared.take().expect("finished worker result");
        let (id, result) = self
            .holders
            .preparations_mut()
            .finish_background(|callback| Ok(prepared.apply_scheduled(session, callback)))?
            .context("running holder callback disappeared")?;
        ensure!(id == running.id, "running holder callback changed");
        if let Err(failure) = result {
            if failure.error.is::<WorldIoBusy>() {
                running.prepared = Some(failure.prepared);
                self.running = Some(running);
                return Ok(false);
            }
            crate::generation_staging::discard_async(failure.prepared);
            if self.holders.preparations_mut().running_id() == Some(id) {
                self.fail_running(id, failure.error)?;
            } else {
                eprintln!("Saved ticking callback failed: {:#}", failure.error);
            }
        }
        Ok(true)
    }

    fn fail_queued(&mut self, event: TickingExecutorEvent, error: anyhow::Error) -> Result<()> {
        let message = format!("{error:#}");
        ensure!(
            self.holders.next_executor_event() == Some(event),
            "holder event changed"
        );
        let mut invoked = false;
        let result = self.holders.preparations_mut().dispatch_next(|callback| {
            invoked = true;
            callback.dispatch(|_| anyhow::bail!("{message}"), |_| Ok(()), |_| Ok(()))
        });
        ensure!(invoked, "failed holder callback disappeared");
        if let Ok(Some((_, false))) | Ok(None) = result {
            anyhow::bail!("failed holder callback was not consumed");
        }
        eprintln!("Saved ticking callback failed: {message}");
        Ok(())
    }

    fn fail_running(&mut self, id: TickingRequestId, error: anyhow::Error) -> Result<()> {
        let message = format!("{error:#}");
        ensure!(
            self.holders.preparations_mut().running_id() == Some(id),
            "running holder callback changed"
        );
        let mut invoked = false;
        let result = self
            .holders
            .preparations_mut()
            .finish_background(|callback| {
                invoked = true;
                callback.finish_background_callback(
                    |_| anyhow::bail!("{message}"),
                    |_| Ok(()),
                    |_| Ok(()),
                )
            });
        ensure!(
            invoked && result.is_err(),
            "failed running callback was not consumed"
        );
        ensure!(
            self.holders.preparations_mut().running_id() != Some(id),
            "failed callback is still running"
        );
        eprintln!("Saved ticking callback failed: {message}");
        Ok(())
    }
}
