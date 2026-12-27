use anyhow::{Context, Result, bail, ensure};
use native_session::{
    accessible_chunk::{GenerationFuture, GenerationFutureId},
    chunk_visibility::{
        FullChunkStatus, FullStatusConfirmation, FutureObservation, HolderStatus,
        HolderStatusCallbacks, StatusConfirmation,
    },
    distance_updates::DistanceUpdateDriver,
    loading_chunks::{LoadingLevelChange, unloaded_level},
    loading_holders::LoadingHolders,
    ticking_preparation::{
        AccessibleConfirmationLinks, AccessibleRequestId, EntityListenerId, EntityRequestId,
        FullFuture, FullFutureId, FullFutureResult, TickingExecutorEvent, TickingPreparations,
        TickingRequestId, TickingStatusFuture, entity_ticking_dependencies,
    },
};
use native_world::loaded::ChunkPos;

#[derive(Clone)]
enum Future {
    Accessible(AccessibleRequestId),
    Ticking(TickingStatusFuture),
}

struct Bridge {
    queue: TickingPreparations,
    links: AccessibleConfirmationLinks,
    full: Option<AccessibleRequestId>,
    block: Option<TickingRequestId>,
    entity: Option<EntityRequestId>,
    statuses: Vec<FullChunkStatus>,
}

impl Bridge {
    fn new() -> Result<Self> {
        let queue = TickingPreparations::with_entity_tracking();
        let links = AccessibleConfirmationLinks::new(&queue)?;
        Ok(Self {
            queue,
            links,
            full: None,
            block: None,
            entity: None,
            statuses: Vec::new(),
        })
    }

    fn finish_block(&mut self, exceptional: bool) -> Result<()> {
        for index in 0..9 {
            self.queue.complete(
                FullFutureId(100 + index),
                if exceptional && index == 0 {
                    FullFutureResult::Exceptional
                } else {
                    FullFutureResult::Full
                },
            )?;
        }
        if let Some(TickingExecutorEvent::BlockQueued(id)) = self.queue.peek_executor_event() {
            let (actual, consumed) = self
                .queue
                .dispatch_next(|preparation| {
                    preparation.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(()))
                })?
                .context("block callback missing")?;
            ensure!(actual == id && consumed, "wrong block callback");
            ensure!(
                self.queue.next_executor_event() == Some(TickingExecutorEvent::BlockQueued(id)),
                "block callback left its executor position"
            );
        }
        Ok(())
    }

    fn finish_entity(&mut self, exceptional: bool) -> Result<()> {
        for index in 0..25 {
            self.queue.complete(
                FullFutureId(200 + index),
                if exceptional && index == 0 {
                    FullFutureResult::Exceptional
                } else {
                    FullFutureResult::Full
                },
            )?;
        }
        Ok(())
    }

    fn drain(&mut self, holder: &mut HolderStatus) -> Result<()> {
        while let Some(event) = self.queue.next_executor_event() {
            let TickingExecutorEvent::AccessibleStatus(listener) = event else {
                bail!("unexpected executor event {event:?}");
            };
            let notification = self.links.take_queued(&self.queue, listener)?;
            notification.acknowledge(holder)?;
            self.statuses.push(notification.status());
        }
        Ok(())
    }
}

impl HolderStatusCallbacks for Bridge {
    type Future = Future;

    fn prepare_future(&mut self, status: FullChunkStatus) -> Result<Future> {
        let center = ChunkPos { x: 0, z: 0 };
        Ok(match status {
            FullChunkStatus::Full => {
                let id = AccessibleRequestId(0);
                let mut index = 0_u64;
                self.queue.start_accessible(id, center, |_, _| {
                    let future = GenerationFuture {
                        id: GenerationFutureId(1000 + index),
                        result: None,
                    };
                    index += 1;
                    Some(future)
                })?;
                self.full = Some(id);
                Future::Accessible(id)
            }
            FullChunkStatus::BlockTicking => {
                let id = TickingRequestId(0);
                let mut index = 0_u64;
                self.queue.start(id, center, |_| {
                    let future = FullFuture {
                        id: FullFutureId(100 + index),
                        result: None,
                    };
                    index += 1;
                    Some(future)
                })?;
                self.block = Some(id);
                Future::Ticking(self.queue.block_status_future(id)?)
            }
            FullChunkStatus::EntityTicking => {
                let id = EntityRequestId(0);
                let mut index = 0_u64;
                self.queue.start_entity(id, center, |_| {
                    let future = FullFuture {
                        id: FullFutureId(200 + index),
                        result: None,
                    };
                    index += 1;
                    Some(future)
                })?;
                self.entity = Some(id);
                Future::Ticking(self.queue.entity_status_future(id)?)
            }
            FullChunkStatus::Inaccessible => bail!("inaccessible has no future"),
        })
    }

    fn subscribe(
        &mut self,
        future: Future,
        confirmation: StatusConfirmation,
    ) -> Result<FutureObservation> {
        let center = ChunkPos { x: 0, z: 0 };
        match future {
            Future::Accessible(id) => self.links.subscribe(
                &mut self.queue,
                id,
                center,
                FullStatusConfirmation::try_from(confirmation)?,
            ),
            Future::Ticking(future) => {
                self.links
                    .subscribe_ticking(&mut self.queue, future, center, confirmation)
            }
        }
    }

    fn cancel_confirmation(
        &mut self,
        _: FullChunkStatus,
        confirmation: &StatusConfirmation,
    ) -> Result<()> {
        self.links.cancel(&mut self.queue, confirmation)?;
        Ok(())
    }

    fn demote_future(&mut self, status: FullChunkStatus) -> Result<()> {
        match status {
            FullChunkStatus::Full => {
                self.queue
                    .cancel_accessible(self.full.context("full future missing")?)?;
            }
            FullChunkStatus::BlockTicking => {
                self.queue
                    .cancel(self.block.context("block future missing")?)
                    .context("block future missing")?;
            }
            FullChunkStatus::EntityTicking => {
                self.queue
                    .cancel_entity(self.entity.context("entity future missing")?)?;
            }
            FullChunkStatus::Inaccessible => bail!("inaccessible has no future"),
        }
        Ok(())
    }

    fn enqueue_notification(&mut self, _: FullChunkStatus) -> Result<()> {
        bail!("status must be queued by the actual future")
    }

    fn notify_immediately(&mut self, status: FullChunkStatus) -> Result<()> {
        self.statuses.push(status);
        Ok(())
    }
}

fn trace(name: &str) -> Result<String> {
    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    match name {
        "block" => {
            holder.update(32, &mut bridge)?;
            bridge.finish_block(false)?;
        }
        "entity" => {
            holder.update(31, &mut bridge)?;
            bridge.finish_entity(false)?;
        }
        "block_cancel" => {
            holder.update(32, &mut bridge)?;
            holder.update(33, &mut bridge)?;
            bridge.finish_block(false)?;
        }
        "block_late" => {
            holder.update(32, &mut bridge)?;
            bridge.finish_block(false)?;
            holder.update(33, &mut bridge)?;
        }
        "entity_cancel" => {
            holder.update(31, &mut bridge)?;
            holder.update(32, &mut bridge)?;
            bridge.finish_entity(false)?;
        }
        "entity_late" => {
            holder.update(31, &mut bridge)?;
            bridge.finish_entity(false)?;
            holder.update(32, &mut bridge)?;
        }
        "block_entity" => {
            holder.update(32, &mut bridge)?;
            bridge.finish_block(false)?;
            holder.update(31, &mut bridge)?;
            bridge.finish_entity(false)?;
        }
        "entity_failed" => {
            holder.update(31, &mut bridge)?;
            bridge.finish_entity(true)?;
        }
        "block_failed" => {
            holder.update(32, &mut bridge)?;
            bridge.finish_block(true)?;
        }
        _ => bail!("unknown trace"),
    }
    bridge.drain(&mut holder)?;
    let statuses: Vec<_> = bridge
        .statuses
        .iter()
        .map(|status| match status {
            FullChunkStatus::Inaccessible => "INACCESSIBLE",
            FullChunkStatus::Full => "FULL",
            FullChunkStatus::BlockTicking => "BLOCK_TICKING",
            FullChunkStatus::EntityTicking => "ENTITY_TICKING",
        })
        .collect();
    Ok(format!(
        "S {name} {}",
        if statuses.is_empty() {
            "-".to_owned()
        } else {
            statuses.join(",")
        }
    ))
}

const CASES: [&str; 9] = [
    "block",
    "entity",
    "block_cancel",
    "block_late",
    "entity_cancel",
    "entity_late",
    "block_entity",
    "entity_failed",
    "block_failed",
];

#[derive(Default)]
struct Capture(Option<StatusConfirmation>);

impl HolderStatusCallbacks for Capture {
    type Future = ();
    fn prepare_future(&mut self, _: FullChunkStatus) -> Result<()> {
        Ok(())
    }
    fn subscribe(&mut self, _: (), confirmation: StatusConfirmation) -> Result<FutureObservation> {
        self.0 = Some(confirmation);
        Ok(FutureObservation::Pending)
    }
    fn cancel_confirmation(&mut self, _: FullChunkStatus, _: &StatusConfirmation) -> Result<()> {
        Ok(())
    }
    fn demote_future(&mut self, _: FullChunkStatus) -> Result<()> {
        Ok(())
    }
    fn enqueue_notification(&mut self, _: FullChunkStatus) -> Result<()> {
        Ok(())
    }
    fn notify_immediately(&mut self, _: FullChunkStatus) -> Result<()> {
        Ok(())
    }
}

fn captured_confirmation(level: i32) -> Result<(HolderStatus, StatusConfirmation)> {
    let mut holder = HolderStatus::default();
    let mut capture = Capture::default();
    holder.update(level, &mut capture)?;
    Ok((holder, capture.0.context("confirmation missing")?))
}

fn dependent_trace(entity: bool, cancel_middle: bool, mixed: bool) -> Result<String> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut queue = TickingPreparations::with_entity_tracking();
    let mut links = AccessibleConfirmationLinks::new(&queue)?;
    let (base, count, future) = if entity {
        let mut index = 0;
        queue.start_entity(EntityRequestId(1), center, |_| {
            let id = FullFutureId(200 + index);
            index += 1;
            Some(FullFuture { id, result: None })
        })?;
        (200, 25, queue.entity_status_future(EntityRequestId(1))?)
    } else {
        let mut index = 0;
        queue.start(TickingRequestId(1), center, |_| {
            let id = FullFutureId(100 + index);
            index += 1;
            Some(FullFuture { id, result: None })
        })?;
        (100, 9, queue.block_status_future(TickingRequestId(1))?)
    };
    let mut owners = Vec::new();
    for label in ['A', 'B', 'C'] {
        let (holder, token) = captured_confirmation(if entity { 31 } else { 32 })?;
        links.subscribe_ticking(&mut queue, future.clone(), center, token.clone())?;
        owners.push((label, holder, token));
        if mixed && label == 'A' {
            ensure!(entity, "mixed listener requires the entity future");
            queue.register_entity_listener(EntityRequestId(1), EntityListenerId(42))?;
        }
    }
    if cancel_middle {
        assert!(links.cancel(&mut queue, &owners[1].2)?);
    }
    for index in 0..count {
        queue.complete(FullFutureId(base + index), FullFutureResult::Full)?;
    }
    if !entity {
        let event = queue
            .peek_executor_event()
            .context("block callback missing")?;
        queue.dispatch_next(|callback| callback.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(())))?;
        ensure!(
            queue.next_executor_event() == Some(event),
            "block callback order differs"
        );
    }
    let mut labels = Vec::new();
    while let Some(event) = queue.next_executor_event() {
        match event {
            TickingExecutorEvent::AccessibleStatus(listener) => {
                let notification = links.take_queued(&queue, listener)?;
                let mut matched = None;
                for (label, holder, _) in &mut owners {
                    if notification.acknowledge(holder)? {
                        ensure!(
                            matched.replace(*label).is_none(),
                            "multiple confirmation owners"
                        );
                    }
                }
                labels.push(matched.context("confirmation owner missing")?);
            }
            TickingExecutorEvent::EntityListener {
                listener: EntityListenerId(42),
                ..
            } if mixed => labels.push('P'),
            _ => bail!("unexpected executor event {event:?}"),
        }
    }
    ensure!(
        links.pending_len() == 0,
        "confirmation bindings were not released"
    );
    let name = if entity { "allof" } else { "direct" };
    let suffix = if cancel_middle {
        "_cancel"
    } else if mixed {
        "_mixed"
    } else {
        ""
    };
    Ok(format!(
        "M {name}{suffix} {}",
        labels
            .iter()
            .map(char::to_string)
            .collect::<Vec<_>>()
            .join(",")
    ))
}

#[test]
fn ticking_status_uses_the_actual_future_and_keeps_queued_events() -> Result<()> {
    let traces = CASES.into_iter().map(trace).collect::<Result<Vec<_>>>()?;
    assert_eq!(
        traces,
        [
            "S block BLOCK_TICKING",
            "S entity ENTITY_TICKING",
            "S block_cancel FULL",
            "S block_late FULL,BLOCK_TICKING",
            "S entity_cancel BLOCK_TICKING",
            "S entity_late BLOCK_TICKING,ENTITY_TICKING",
            "S block_entity BLOCK_TICKING,ENTITY_TICKING",
            "S entity_failed -",
            "S block_failed -",
        ]
    );
    assert_eq!(dependent_trace(false, false, false)?, "M direct C,B,A");
    assert_eq!(dependent_trace(false, true, false)?, "M direct_cancel C,A");
    assert_eq!(dependent_trace(true, false, false)?, "M allof A,B,C");
    assert_eq!(dependent_trace(true, false, true)?, "M allof_mixed A,P,B,C");
    Ok(())
}

#[test]
fn ticking_status_survives_or_cancels_a_running_block_callback() -> Result<()> {
    for (cancel, fail) in [(false, false), (true, false), (false, true)] {
        let mut holder = HolderStatus::default();
        let mut bridge = Bridge::new()?;
        holder.update(32, &mut bridge)?;
        for index in 0..9 {
            bridge
                .queue
                .complete(FullFutureId(100 + index), FullFutureResult::Full)?;
        }
        let (id, fork) = bridge
            .queue
            .fork_next_background()?
            .context("block callback missing")?;
        ensure!(
            bridge.queue.begin_next_background(&fork)? == Some(id),
            "wrong block callback"
        );
        ensure!(
            bridge.queue.next_executor_event() == Some(TickingExecutorEvent::BlockQueued(id)),
            "block callback was not at the executor head"
        );
        if cancel {
            holder.update(33, &mut bridge)?;
        }
        let (mut postprocess, mut unpack, mut after) = (0, 0, 0);
        let finished = bridge.queue.finish_background(|preparation| {
            preparation.finish_background_callback(
                |_| {
                    postprocess += 1;
                    if fail {
                        bail!("postprocess failed");
                    }
                    Ok(())
                },
                |_| {
                    unpack += 1;
                    Ok(())
                },
                |_| {
                    after += 1;
                    Ok(())
                },
            )
        });
        if fail {
            assert!(finished.is_err());
            holder.update(33, &mut bridge)?;
        } else {
            assert_eq!(finished?, Some((id, true)));
        }
        assert_eq!(
            (postprocess, unpack, after),
            if fail { (1, 0, 0) } else { (1, 1, 1) }
        );
        assert_eq!(bridge.queue.running_id(), None);
        bridge.drain(&mut holder)?;
        assert_eq!(
            bridge.statuses,
            if cancel || fail {
                vec![FullChunkStatus::Full]
            } else {
                vec![FullChunkStatus::BlockTicking]
            }
        );
        assert_eq!(bridge.links.pending_len(), 0);
    }
    Ok(())
}

#[test]
fn already_completed_entity_future_checks_status_position_and_owner() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut queue = TickingPreparations::with_entity_tracking();
    queue.start_entity(EntityRequestId(1), center, |_| {
        Some(FullFuture {
            id: FullFutureId(1),
            result: Some(FullFutureResult::Full),
        })
    })?;
    let future = queue.entity_status_future(EntityRequestId(1))?;
    let mut links = AccessibleConfirmationLinks::new(&queue)?;
    let (_, wrong_status) = captured_confirmation(32)?;
    assert!(
        links
            .subscribe_ticking(&mut queue, future.clone(), center, wrong_status)
            .is_err()
    );
    let (mut holder, token) = captured_confirmation(31)?;
    assert!(
        links
            .subscribe_ticking(
                &mut queue,
                future.clone(),
                ChunkPos { x: 1, z: 0 },
                token.clone()
            )
            .is_err()
    );
    let mut foreign = TickingPreparations::with_entity_tracking();
    assert!(
        links
            .subscribe_ticking(&mut foreign, future.clone(), center, token.clone())
            .is_err()
    );
    assert!(matches!(
        links.subscribe_ticking(&mut queue, future, center, token.clone())?,
        FutureObservation::Pending
    ));
    assert!(!links.cancel(&mut queue, &token)?);
    let Some(TickingExecutorEvent::AccessibleStatus(listener)) = queue.next_executor_event() else {
        bail!("completed entity future did not queue its notification");
    };
    let notification = links.take_queued(&queue, listener)?;
    assert!(notification.acknowledge(&mut holder)?);
    assert_eq!(notification.status(), FullChunkStatus::EntityTicking);
    assert_eq!(links.pending_len(), 0);
    Ok(())
}

#[test]
fn live_holder_entity_future_keeps_an_already_queued_status_on_demotion() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new()?;
    let mut center_identity = None;
    for position in entity_ticking_dependencies(center) {
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level: if position == center { 31 } else { 33 },
            })?
            .context("holder was not created")?;
        holders.update_highest_allowed_status(identity)?;
        if position == center {
            center_identity = Some(identity);
        }
    }
    let center_identity = center_identity.context("center holder missing")?;
    holders.update_futures(center_identity)?;
    let future = holders
        .ticking_status_future(center, FullChunkStatus::EntityTicking)?
        .context("actual holder future missing")?;
    let (mut owner, token) = captured_confirmation(31)?;
    let mut links = AccessibleConfirmationLinks::new(holders.preparations_mut())?;
    links.subscribe_ticking(holders.preparations_mut(), future, center, token)?;
    let mut requests = Vec::new();
    while let Some(request) = holders.next_generation_request() {
        requests.push(request);
    }
    assert_eq!(requests.len(), 25);
    for request in requests {
        assert!(holders.complete_full_generation(request)?);
    }

    let identity = holders
        .schedule(LoadingLevelChange {
            position: center,
            previous: 31,
            level: 32,
        })?
        .context("holder demotion missing")?;
    holders.update_highest_allowed_status(identity)?;
    holders.update_futures(identity)?;
    owner.update(32, &mut Capture::default())?;
    assert!(
        holders
            .ticking_status_future(center, FullChunkStatus::EntityTicking)?
            .is_none()
    );
    assert!(
        holders
            .ticking_status_future(center, FullChunkStatus::BlockTicking)?
            .is_some()
    );
    holders.reap_retired();

    let mut observed = Vec::new();
    while let Some(event) = holders.peek_executor_event() {
        match event {
            TickingExecutorEvent::BlockQueued(expected) => {
                let (id, consumed) = holders
                    .preparations_mut()
                    .dispatch_next(|callback| {
                        callback.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(()))
                    })?
                    .context("block callback missing")?;
                ensure!(id == expected && consumed, "block callback order changed");
                ensure!(
                    holders.next_executor_event() == Some(event),
                    "block event changed"
                );
            }
            TickingExecutorEvent::AccessibleStatus(listener) => {
                ensure!(
                    holders.next_executor_event() == Some(event),
                    "status event changed"
                );
                let notification = links.take_queued(holders.preparations_mut(), listener)?;
                assert!(!notification.acknowledge(&mut owner)?);
                observed.push(notification.status());
            }
            _ => bail!("unexpected executor event {event:?}"),
        }
    }
    assert_eq!(observed, [FullChunkStatus::EntityTicking]);
    assert_eq!(links.pending_len(), 0);
    Ok(())
}

#[test]
fn queued_status_keeps_its_original_future_when_request_ids_are_reused() -> Result<()> {
    use native_session::accessible_chunk::GenerationFutureResult;
    let center = ChunkPos { x: 0, z: 0 };
    for entity in [false, true] {
        let mut queue = TickingPreparations::with_entity_tracking();
        let mut links = AccessibleConfirmationLinks::new(&queue)?;
        let future = if entity {
            queue.start_entity(EntityRequestId(1), center, |_| {
                Some(FullFuture {
                    id: FullFutureId(10),
                    result: None,
                })
            })?;
            queue.entity_status_future(EntityRequestId(1))?
        } else {
            queue.start(TickingRequestId(1), center, |_| {
                Some(FullFuture {
                    id: FullFutureId(10),
                    result: None,
                })
            })?;
            queue.block_status_future(TickingRequestId(1))?
        };
        let (mut holder, token) = captured_confirmation(if entity { 31 } else { 32 })?;
        links.subscribe_ticking(&mut queue, future.clone(), center, token)?;
        queue.complete(FullFutureId(10), FullFutureResult::Full)?;
        if !entity {
            let event = queue
                .peek_executor_event()
                .context("block callback missing")?;
            queue
                .dispatch_next(|callback| callback.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(())))?;
            ensure!(
                queue.next_executor_event() == Some(event),
                "block callback order differs"
            );
            assert!(queue.retire(TickingRequestId(1))?);
            queue.start(TickingRequestId(1), center, |_| {
                Some(FullFuture {
                    id: FullFutureId(11),
                    result: None,
                })
            })?;
        } else {
            assert!(queue.retire_entity(EntityRequestId(1))?);
            queue.start_entity(EntityRequestId(1), center, |_| {
                Some(FullFuture {
                    id: FullFutureId(11),
                    result: None,
                })
            })?;
        }
        let current = if entity {
            queue.entity_status_future(EntityRequestId(1))?
        } else {
            queue.block_status_future(TickingRequestId(1))?
        };
        let (_, current_token) = captured_confirmation(if entity { 31 } else { 32 })?;
        links.subscribe_ticking(&mut queue, current, center, current_token.clone())?;
        let (_, stale_token) = captured_confirmation(if entity { 31 } else { 32 })?;
        assert!(
            links
                .subscribe_ticking(&mut queue, future, center, stale_token)
                .is_err()
        );
        let Some(TickingExecutorEvent::AccessibleStatus(listener)) = queue.next_executor_event()
        else {
            bail!("queued ticking status missing");
        };
        let notification = links.take_queued(&queue, listener)?;
        assert!(notification.acknowledge(&mut holder)?);
        assert_eq!(links.pending_len(), 1);
        assert!(links.cancel(&mut queue, &current_token)?);
        assert_eq!(links.pending_len(), 0);
    }

    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    holder.update(33, &mut bridge)?;
    for index in 0..9 {
        bridge.queue.complete_generation(
            GenerationFutureId(1000 + index),
            if index == 4 {
                GenerationFutureResult::LevelChunk
            } else {
                GenerationFutureResult::ProtoChunk
            },
        )?;
    }
    assert!(bridge.queue.retire_accessible(AccessibleRequestId(0))?);
    let mut index = 0;
    bridge
        .queue
        .start_accessible(AccessibleRequestId(0), center, |_, _| {
            let id = GenerationFutureId(3000 + index);
            index += 1;
            Some(GenerationFuture { id, result: None })
        })?;
    let (_, current_token) = captured_confirmation(33)?;
    bridge.links.subscribe(
        &mut bridge.queue,
        AccessibleRequestId(0),
        center,
        FullStatusConfirmation::try_from(current_token.clone())?,
    )?;
    bridge.drain(&mut holder)?;
    assert_eq!(bridge.statuses, [FullChunkStatus::Full]);
    assert_eq!(bridge.links.pending_len(), 1);
    assert!(bridge.links.cancel(&mut bridge.queue, &current_token)?);
    assert_eq!(bridge.links.pending_len(), 0);
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn ticking_status_confirmations_match_java_26_3() -> Result<()> {
    use std::{path::PathBuf, process::Command};
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("libraries missing")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let source = temp.path().join("TickingStatusBridgeOracle.java");
    std::fs::write(&source, include_str!("java/TickingStatusBridgeOracle.java"))?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("-d")
        .arg(temp.path())
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("TickingStatusBridgeOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let java: Vec<_> = std::str::from_utf8(&output.stdout)?
        .lines()
        .filter(|line| line.starts_with("S "))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        CASES.into_iter().map(trace).collect::<Result<Vec<_>>>()?,
        java
    );
    let java_order: Vec<_> = std::str::from_utf8(&output.stdout)?
        .lines()
        .filter(|line| line.starts_with("M "))
        .map(str::to_owned)
        .collect();
    let rust_order = [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, false, true),
    ]
    .into_iter()
    .map(|(entity, cancel, mixed)| dependent_trace(entity, cancel, mixed))
    .collect::<Result<Vec<_>>>()?;
    assert_eq!(rust_order, java_order);
    Ok(())
}
