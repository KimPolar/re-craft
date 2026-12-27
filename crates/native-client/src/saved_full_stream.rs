//! Resolve holder FULL requests from a locked saved world without blocking the
//! event loop. A saved chunk must also attach to the matching live session
//! before its holder future can complete.

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread,
};

use anyhow::{Context, Result, ensure};
use native_persistence::{
    nbt,
    save::{WorldIoBusy, WorldReadStamp, WorldSessionGuard},
    world::{DimensionId, WorldReader},
};
use native_session::{
    loaded::LoadedSession,
    loading_holders::{FullGenerationRequest, FullReadPermit, LoadingHolders, LoadingHoldersOwner},
};
use native_world::loaded::ChunkPos;

use crate::chunk_stream::{
    CapturedMissingGeneration, ChunkStreamer, MissingGenerationCaptureWorker,
    MissingGenerationTargets,
};

const MAX_PENDING: usize = 128;
const READER_QUEUE: usize = 8;

struct ReadRequest {
    id: u64,
    position: ChunkPos,
    stamp: WorldReadStamp,
    permit: FullReadPermit,
}

impl ReadRequest {
    fn abandoned(&self) -> bool {
        !self.permit.is_active()
    }
}

struct ReadReply {
    id: u64,
    result: ReadResult,
}

enum ReadResult {
    Full([u8; 32]),
    Missing,
    Incomplete,
    Busy,
    Failed(String),
    Stale,
}

impl ReadResult {
    fn from_error(error: anyhow::Error) -> Self {
        if error.is::<WorldIoBusy>() {
            Self::Busy
        } else {
            Self::Failed(format!("{error:#}"))
        }
    }
}

enum PendingState {
    Unsent,
    Reading,
    Full([u8; 32]),
    Missing,
    Incomplete,
    Generating,
    Failed(String),
}

/// Cancelled queued reads never enter the world reader. A read already in
/// progress can finish, but its result is discarded if its owner went away.
fn serve_reads(
    requests: Receiver<ReadRequest>,
    replies: mpsc::Sender<ReadReply>,
    stopped: &AtomicBool,
    mut read: impl FnMut(&ReadRequest) -> Option<ReadResult>,
) {
    while let Ok(request) = requests.recv() {
        if stopped.load(Ordering::Acquire) {
            break;
        }
        if request.abandoned() {
            continue;
        }
        let Some(result) = read(&request) else {
            continue;
        };
        if stopped.load(Ordering::Acquire) {
            break;
        }
        if request.abandoned() {
            continue;
        }
        if replies
            .send(ReadReply {
                id: request.id,
                result,
            })
            .is_err()
        {
            break;
        }
    }
}

struct Pending {
    id: u64,
    request: FullGenerationRequest,
    state: PendingState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SavedFullUnavailable {
    Missing,
    Incomplete,
}

/// One absent holder request being generated. The bridge keeps ownership of
/// the original FULL request until a saved, attached result is verified.
#[must_use]
pub(crate) struct MissingHolderGeneration {
    stream: Arc<()>,
    id: u64,
    targets: MissingGenerationTargets,
}

impl MissingHolderGeneration {
    pub fn position(&self) -> ChunkPos {
        self.targets.targets()[0]
    }
}

pub(crate) struct MissingHolderCaptureStartError {
    pub generation: MissingHolderGeneration,
    pub error: anyhow::Error,
}

/// A capture and the holder assignment that authorized it. The bridge keeps
/// the original request, so cancelling this worker never completes a future.
pub(crate) struct MissingHolderCapture {
    generation: MissingHolderGeneration,
    worker: MissingGenerationCaptureWorker,
}

impl MissingHolderCapture {
    pub fn position(&self) -> ChunkPos {
        self.generation.position()
    }

    pub fn cancel(&self) {
        self.worker.cancel();
    }

    pub fn try_result(
        &mut self,
        bridge: &SavedFullStream,
        holders: &LoadingHolders,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<CapturedMissingGeneration>> {
        let current = match bridge.missing_generation_is_current(
            &self.generation,
            holders,
            streamer,
            session,
        ) {
            Ok(current) => current,
            Err(error) => {
                self.worker.cancel();
                return Err(error);
            }
        };
        if !current {
            self.worker.cancel();
            anyhow::bail!("holder generation capture became stale");
        }
        let result = self.worker.try_result(streamer, session)?;
        if let Some(captured) = result {
            let current =
                bridge.missing_generation_is_current(&self.generation, holders, streamer, session);
            match current {
                Ok(true) => {}
                Ok(false) => {
                    crate::generation_staging::discard_async(captured);
                    anyhow::bail!("holder generation capture became stale");
                }
                Err(error) => {
                    crate::generation_staging::discard_async(captured);
                    return Err(error);
                }
            }
            Ok(Some(captured))
        } else {
            Ok(None)
        }
    }

    /// Recover the assignment after completion, cancellation or failure. A
    /// still-running worker is cancelled when it is dropped.
    pub fn into_generation(self) -> MissingHolderGeneration {
        self.generation
    }
}

/// The FULL reader and holder coordinator must be retired together. A missing
/// or unfinished saved chunk remains pending for the generation path; this
/// bridge never manufactures a completed future for it.
pub(crate) struct SavedFullStream {
    identity: Arc<()>,
    owner: LoadingHoldersOwner,
    world_dir: PathBuf,
    guard: WorldSessionGuard,
    dimension: DimensionId,
    stamp: WorldReadStamp,
    requests: Option<SyncSender<ReadRequest>>,
    replies: Receiver<ReadReply>,
    stopped: Arc<AtomicBool>,
    pending: VecDeque<Pending>,
    deferred: VecDeque<Pending>,
    deferred_retire_cursor: usize,
    next_id: u64,
}

impl SavedFullStream {
    /// A completed or recovered writer invalidates this reader's old inputs.
    pub fn is_current(&self) -> bool {
        self.stamp.is_current()
    }

    /// Open the world on the worker, not on the UI/simulation thread.
    pub fn start(
        world_dir: PathBuf,
        dimension: DimensionId,
        guard: WorldSessionGuard,
        session: &LoadedSession,
        holders: &LoadingHolders,
    ) -> Result<Self> {
        let stamp = guard.read_stamp()?;
        session.validate_saved_holder_world(&stamp, &dimension)?;
        let (requests, receiver) = mpsc::sync_channel::<ReadRequest>(READER_QUEUE);
        let (sender, replies) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let worker_world_dir = world_dir.clone();
        let worker_guard = guard.clone();
        let worker_dimension = dimension.clone();
        thread::Builder::new()
            .name("minecraft-holder-full-reader".into())
            .spawn(move || {
                let mut reader = None;
                serve_reads(receiver, sender, &worker_stopped, |request| {
                    let result = if !request.stamp.is_current() {
                        ReadResult::Stale
                    } else {
                        let mut opening_error = None;
                        if reader.is_none() {
                            match WorldReader::open_with_session(
                                &worker_world_dir,
                                worker_dimension.clone(),
                                worker_guard.clone(),
                            ) {
                                Ok(opened) => reader = Some(opened),
                                Err(error) => opening_error = Some(error),
                            }
                        }
                        if request.abandoned() {
                            return None;
                        }
                        match &mut reader {
                            Some(reader) => {
                                match reader.read_chunk(request.position.x, request.position.z) {
                                    Ok(None) => ReadResult::Missing,
                                    Ok(Some(chunk)) if !chunk.is_full() => ReadResult::Incomplete,
                                    Ok(Some(chunk)) => {
                                        if request.abandoned() {
                                            return None;
                                        }
                                        match nbt::fingerprint(&chunk.document) {
                                            Ok(source) => ReadResult::Full(source),
                                            Err(error) => ReadResult::Failed(format!("{error:#}")),
                                        }
                                    }
                                    Err(error) => ReadResult::from_error(error),
                                }
                            }
                            None => ReadResult::from_error(opening_error.expect("opening failed")),
                        }
                    };
                    if matches!(result, ReadResult::Failed(_)) {
                        // A later explicit retry must be able to reopen a
                        // repaired path or recover from a transient read.
                        reader = None;
                    }
                    Some(if request.stamp.is_current() {
                        result
                    } else {
                        ReadResult::Stale
                    })
                });
            })
            .context("cannot start saved FULL reader")?;
        Ok(Self {
            identity: Arc::new(()),
            owner: holders.owner(),
            world_dir,
            guard,
            dimension,
            stamp,
            requests: Some(requests),
            replies,
            stopped,
            pending: VecDeque::new(),
            deferred: VecDeque::new(),
            deferred_retire_cursor: 0,
            next_id: 0,
        })
    }

    /// Service disk requests and publish only results still matching the
    /// attached session. The caller controls tick and executor ordering.
    pub fn service(
        &mut self,
        holders: &mut LoadingHolders,
        streamer: &mut ChunkStreamer,
        session: &mut LoadedSession,
    ) -> Result<usize> {
        ensure!(
            self.requests.is_some() && !self.stopped.load(Ordering::Acquire),
            "saved FULL reader is closed"
        );
        ensure!(
            holders.belongs_to_owner(&self.owner),
            "saved FULL reader belongs to another holder coordinator"
        );
        session.validate_saved_holder_world(&self.stamp, &self.dimension)?;
        streamer.validate_holder_world(&self.stamp, &self.dimension)?;
        session.set_holder_dependencies(
            &self.stamp,
            &self.dimension,
            Arc::clone(holders.required_full_positions()),
        )?;
        let current = match self.guard.read_stamp() {
            Ok(current) => current,
            Err(error) if error.is::<WorldIoBusy>() => {
                // A read-only source capture temporarily reserves disk I/O.
                // Retire demoted holder requests without waiting for that I/O;
                // an actual writer advances the epoch and is still rejected.
                ensure!(
                    self.stamp.is_current(),
                    "saved FULL world changed; reopen the holder coordinator"
                );
                for _ in 0..self.pending.len() {
                    let pending = self.pending.pop_front().expect("pending read exists");
                    match holders.generation_request_needed(&pending.request) {
                        Ok(false) => {
                            holders.discard_unneeded_generation_request(pending.request)?
                        }
                        Ok(true) => self.pending.push_back(pending),
                        Err(error) => {
                            self.pending.push_front(pending);
                            return Err(error);
                        }
                    }
                }
                return Ok(0);
            }
            Err(error) => return Err(error),
        };
        ensure!(
            current.epoch() == self.stamp.epoch() && self.stamp.is_current(),
            "saved FULL world changed; reopen the holder coordinator"
        );
        streamer.service(session)?;

        loop {
            match self.replies.try_recv() {
                Ok(reply) => {
                    let Some(pending) = self.pending.iter_mut().find(|entry| entry.id == reply.id)
                    else {
                        // A demoted holder may have cancelled this read.
                        continue;
                    };
                    ensure!(
                        matches!(pending.state, PendingState::Reading),
                        "saved FULL read completed twice"
                    );
                    pending.state = match reply.result {
                        ReadResult::Full(source) => PendingState::Full(source),
                        ReadResult::Missing => PendingState::Missing,
                        ReadResult::Incomplete => PendingState::Incomplete,
                        ReadResult::Busy => PendingState::Unsent,
                        ReadResult::Failed(error) => PendingState::Failed(error),
                        ReadResult::Stale => anyhow::bail!("saved FULL read became stale"),
                    };
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    anyhow::bail!("saved FULL reader stopped unexpectedly")
                }
            }
        }

        let _lease = self.stamp.lock_current()?;
        let mut completed = 0;
        for _ in 0..self.pending.len() {
            let pending = self.pending.pop_front().expect("pending read exists");
            match holders.generation_request_needed(&pending.request) {
                Ok(false) => {
                    holders.discard_unneeded_generation_request(pending.request)?;
                    continue;
                }
                Err(error) => {
                    self.pending.push_front(pending);
                    return Err(error);
                }
                Ok(true) => {}
            }
            if let PendingState::Failed(error) = &pending.state {
                let error = anyhow::anyhow!(
                    "saved FULL read failed at {:?}: {error}",
                    pending.request.position()
                );
                self.pending.push_front(pending);
                return Err(error);
            }
            let ready_source = if let PendingState::Full(source) = pending.state {
                match session.register_saved_holder_ticks(
                    &self.stamp,
                    &self.dimension,
                    pending.request.position(),
                    source,
                ) {
                    Ok(ready) => ready.then_some(source),
                    Err(error) => {
                        self.pending.push_front(pending);
                        return Err(error);
                    }
                }
            } else {
                None
            };
            if let Some(source) = ready_source {
                if holders.complete_saved_full_generation(pending.request, &self.stamp, source)? {
                    completed += 1;
                }
            } else {
                self.pending.push_back(pending);
            }
        }
        drop(_lease);

        while self.pending.len() < MAX_PENDING {
            let next = self
                .next_id
                .checked_add(1)
                .context("saved FULL request identity exhausted")?;
            let Some(request) = holders.next_generation_request() else {
                break;
            };
            let id = self.next_id;
            self.next_id = next;
            self.pending.push_back(Pending {
                id,
                request,
                state: PendingState::Unsent,
            });
        }
        for pending in &mut self.pending {
            if !matches!(pending.state, PendingState::Unsent) {
                continue;
            }
            let request = ReadRequest {
                id: pending.id,
                position: pending.request.position(),
                stamp: self.stamp.clone(),
                permit: pending.request.read_permit(),
            };
            match self
                .requests
                .as_ref()
                .context("saved FULL reader is closed")?
                .try_send(request)
            {
                Ok(()) => pending.state = PendingState::Reading,
                Err(TrySendError::Full(_)) => break,
                Err(TrySendError::Disconnected(_)) => {
                    anyhow::bail!("saved FULL reader stopped unexpectedly")
                }
            }
        }
        Ok(completed)
    }

    /// Missing or unfinished saved chunks need generation, not a fake FULL result.
    pub fn unavailable_positions(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.deferred
            .iter()
            .chain(&self.pending)
            .filter_map(|entry| {
                matches!(
                    entry.state,
                    PendingState::Missing | PendingState::Incomplete
                )
                .then_some(entry.request.position())
            })
    }

    #[cfg(test)]
    pub fn deferred_positions(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.deferred.iter().map(|entry| entry.request.position())
    }

    #[cfg(test)]
    pub fn unavailable_kind(&self, position: ChunkPos) -> Option<SavedFullUnavailable> {
        self.deferred
            .iter()
            .chain(&self.pending)
            .find(|entry| entry.request.position() == position)
            .and_then(|entry| match entry.state {
                PendingState::Missing => Some(SavedFullUnavailable::Missing),
                PendingState::Incomplete => Some(SavedFullUnavailable::Incomplete),
                _ => None,
            })
    }

    /// Transfer a missing/incomplete request to the generation path while
    /// preserving its original holder and executor identity.
    pub fn take_unavailable(&mut self) -> Option<(FullGenerationRequest, SavedFullUnavailable)> {
        let pending = if let Some(pending) = self.remove_deferred(0) {
            pending
        } else {
            let index = self.pending.iter().position(|entry| {
                matches!(
                    entry.state,
                    PendingState::Missing | PendingState::Incomplete
                )
            })?;
            self.pending.remove(index)?
        };
        let kind = match pending.state {
            PendingState::Missing => SavedFullUnavailable::Missing,
            PendingState::Incomplete => SavedFullUnavailable::Incomplete,
            _ => unreachable!("unavailable state was checked"),
        };
        Some((pending.request, kind))
    }

    /// Keep unavailable requests owned by this reader while freeing bounded
    /// disk-read slots. The same requests remain eligible for generation.
    pub fn defer_unavailable(&mut self, limit: usize) {
        while self.deferred.len() < limit {
            let Some(index) = self.pending.iter().position(|entry| {
                matches!(
                    entry.state,
                    PendingState::Missing | PendingState::Incomplete
                )
            }) else {
                break;
            };
            self.deferred
                .push_back(self.pending.remove(index).expect("pending request exists"));
        }
    }

    /// Retire a bounded number of deferred requests whose holders no longer
    /// need them without changing the order used for generation. A failed
    /// holder-identity check retains that request at the same position.
    pub fn retire_deferred(&mut self, holders: &mut LoadingHolders, budget: usize) -> Result<()> {
        ensure!(
            holders.belongs_to_owner(&self.owner),
            "saved FULL reader belongs to another holder coordinator"
        );
        for _ in 0..self.deferred.len().min(budget) {
            let index = self.deferred_retire_cursor;
            let pending = self.deferred.get(index).expect("deferred request exists");
            if holders.generation_request_needed(&pending.request)? {
                self.deferred_retire_cursor = (index + 1) % self.deferred.len();
            } else {
                let pending = self
                    .remove_deferred(index)
                    .expect("deferred request exists");
                holders.discard_unneeded_generation_request(pending.request)?;
            }
        }
        Ok(())
    }

    /// Keep the next bounded retirement check aligned when another path
    /// removes an earlier request from the generation queue.
    fn remove_deferred(&mut self, index: usize) -> Option<Pending> {
        let pending = self.deferred.remove(index)?;
        if index < self.deferred_retire_cursor {
            self.deferred_retire_cursor -= 1;
        }
        if self.deferred_retire_cursor >= self.deferred.len() {
            self.deferred_retire_cursor = 0;
        }
        Some(pending)
    }

    /// Assign an absent holder request to generation once the regular chunk
    /// streamer has independently observed the same missing terrain. Saved
    /// protochunks are deliberately excluded: resuming them requires their
    /// own captured source and cannot use the empty-target path.
    pub fn begin_missing_generation(
        &mut self,
        holders: &LoadingHolders,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<MissingHolderGeneration>> {
        ensure!(
            holders.belongs_to_owner(&self.owner),
            "saved FULL reader belongs to another holder coordinator"
        );
        ensure!(
            self.requests.is_some() && self.stamp.is_current(),
            "saved FULL reader is closed or its world changed"
        );
        session.validate_saved_holder_world(&self.stamp, &self.dimension)?;
        streamer.validate_holder_world(&self.stamp, &self.dimension)?;
        let mut candidates = Vec::new();
        for (index, pending) in self.deferred.iter().enumerate() {
            if !matches!(pending.state, PendingState::Missing)
                || !holders.generation_request_needed(&pending.request)?
            {
                continue;
            }
            candidates.push((true, index, pending.request.position()));
        }
        for (index, pending) in self.pending.iter().enumerate() {
            if !matches!(pending.state, PendingState::Missing)
                || !holders.generation_request_needed(&pending.request)?
            {
                continue;
            }
            candidates.push((false, index, pending.request.position()));
        }
        if candidates.is_empty() {
            return Ok(None);
        }
        let Some(targets) = streamer.first_missing_holder_generation_target(
            session,
            candidates.iter().map(|(_, _, position)| *position),
        ) else {
            return Ok(None);
        };
        let position = targets.targets()[0];
        let (deferred, index) = candidates
            .into_iter()
            .find_map(|(deferred, index, candidate)| {
                (candidate == position).then_some((deferred, index))
            })
            .expect("selected generation candidate exists");
        if deferred {
            if self.pending.len() >= MAX_PENDING {
                let Some(displaced) = self.pending.iter().position(|entry| {
                    matches!(
                        entry.state,
                        PendingState::Missing | PendingState::Incomplete
                    )
                }) else {
                    return Ok(None);
                };
                self.deferred.push_back(
                    self.pending
                        .remove(displaced)
                        .expect("pending request exists"),
                );
            }
            let pending = self
                .remove_deferred(index)
                .expect("deferred request exists");
            self.pending.push_back(pending);
        }
        let pending = if deferred {
            self.pending.back_mut().expect("generation request exists")
        } else {
            &mut self.pending[index]
        };
        pending.state = PendingState::Generating;
        Ok(Some(MissingHolderGeneration {
            stream: Arc::clone(&self.identity),
            id: pending.id,
            targets,
        }))
    }

    /// Check the holder and terrain observations before each asynchronous
    /// generation transition and again before accepting its result.
    pub fn missing_generation_is_current(
        &self,
        generation: &MissingHolderGeneration,
        holders: &LoadingHolders,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<bool> {
        if !Arc::ptr_eq(&self.identity, &generation.stream)
            || !holders.belongs_to_owner(&self.owner)
            || self.requests.is_none()
            || !self.stamp.is_current()
            || !generation.targets.is_current(streamer, session)
        {
            return Ok(false);
        }
        session.validate_saved_holder_world(&self.stamp, &self.dimension)?;
        streamer.validate_holder_world(&self.stamp, &self.dimension)?;
        let Some(pending) = self
            .pending
            .iter()
            .find(|pending| pending.id == generation.id)
        else {
            return Ok(false);
        };
        if !matches!(pending.state, PendingState::Generating) {
            return Ok(false);
        }
        holders.generation_request_needed(&pending.request)
    }

    /// Capture the requested generation dependencies on a worker while
    /// keeping the holder assignment available for retry on startup failure.
    pub fn start_missing_capture(
        &self,
        generation: MissingHolderGeneration,
        holders: &LoadingHolders,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> std::result::Result<MissingHolderCapture, MissingHolderCaptureStartError> {
        let current = self
            .missing_generation_is_current(&generation, holders, streamer, session)
            .and_then(|current| {
                ensure!(current, "holder generation assignment is stale");
                Ok(())
            });
        if let Err(error) = current {
            return Err(MissingHolderCaptureStartError { generation, error });
        }
        match MissingGenerationCaptureWorker::start_opening(
            generation.targets.clone(),
            streamer,
            session,
            self.world_dir.clone(),
            self.dimension.clone(),
            self.guard.clone(),
        ) {
            Ok(worker) => Ok(MissingHolderCapture { generation, worker }),
            Err(error) => Err(MissingHolderCaptureStartError { generation, error }),
        }
    }

    /// Release a generation assignment without completing the holder. A
    /// caller can request a fresh disk read for the current epoch; the regular
    /// FULL/source/attachment checks still decide readiness. A native save
    /// advances the epoch, so its reader must be recreated before retrying.
    pub fn end_missing_generation(
        &mut self,
        generation: MissingHolderGeneration,
        rescan_saved: bool,
    ) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &generation.stream),
            "generation assignment belongs to another saved FULL reader"
        );
        let Some(pending) = self
            .pending
            .iter_mut()
            .find(|pending| pending.id == generation.id)
        else {
            // The holder may have been demoted and discarded while working.
            return Ok(false);
        };
        ensure!(
            matches!(pending.state, PendingState::Generating),
            "generation assignment is no longer active"
        );
        pending.state = if rescan_saved {
            PendingState::Unsent
        } else {
            PendingState::Missing
        };
        Ok(true)
    }

    /// Retry transient read errors only when the caller decides to do so.
    pub fn retry_failed(&mut self) -> usize {
        let mut retried = 0;
        for pending in &mut self.pending {
            if matches!(pending.state, PendingState::Failed(_)) {
                pending.state = PendingState::Unsent;
                retried += 1;
            }
        }
        retried
    }

    /// Return all owned requests before replacing this bridge while retaining
    /// the same holder coordinator. Dropping both with the world needs no wait.
    pub fn return_pending(&mut self, holders: &mut LoadingHolders) -> Result<()> {
        ensure!(
            holders.belongs_to_owner(&self.owner),
            "saved FULL reader belongs to another holder coordinator"
        );
        for pending in self.deferred.iter().chain(&self.pending) {
            holders.generation_request_needed(&pending.request)?;
        }
        self.stopped.store(true, Ordering::Release);
        self.requests.take();
        while let Some(pending) = self.remove_deferred(0).or_else(|| self.pending.pop_front()) {
            holders.defer_generation_request(pending.request)?;
        }
        Ok(())
    }
}

impl Drop for SavedFullStream {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.requests.take();
    }
}

#[cfg(all(test, target_os = "windows"))]
#[path = "saved_full_stream_tests.rs"]
mod tests;
