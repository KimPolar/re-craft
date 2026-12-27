use super::*;
use glam::{IVec3, Vec3};
use native_session::{PlayerState, loaded::BuildBounds};
use std::sync::mpsc;

fn session() -> LoadedSession {
    let player = PlayerState {
        position: Vec3::new(8.5, 1.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: native_session::PlayerPose::Standing,
    };
    let mut session = LoadedSession::new(
        tests::chunk_world(ChunkPos { x: 0, z: 0 }),
        IVec3::ZERO,
        BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .unwrap();
    session.set_random_tick_speed(0);
    session
}

fn terrain(pos: ChunkPos) -> ChunkPayload {
    ChunkPayload {
        world: Some(tests::chunk_world(pos)),
        entities: SavedEntityData::Unavailable,
        poi: SavedPoiData::Missing,
        heightmaps: None,
    }
}

fn other_targets(radius: u32) -> Vec<ChunkPos> {
    targets(ChunkPos { x: 0, z: 0 }, radius)
        .into_iter()
        .filter(|pos| *pos != (ChunkPos { x: 0, z: 0 }))
        .collect()
}

fn pump(streamer: &mut ChunkStreamer, session: &mut LoadedSession) {
    streamer.service(session).unwrap();
    session.update(Duration::from_millis(50));
    thread::sleep(Duration::from_millis(2));
}

#[test]
fn entity_read_does_not_block_the_next_terrain_read() {
    let positions = other_targets(1);
    let first = positions[0];
    let second = positions[1];
    let missing = positions.into_iter().skip(2).collect();
    let (entity_started_tx, entity_started_rx) = mpsc::channel();
    let (allow_second_tx, allow_second_rx) = mpsc::channel();
    let (terrain_done_tx, terrain_done_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut streamer = ChunkStreamer::with_split_entity_source(
        1,
        missing,
        move |pos, retry| {
            assert!(!retry);
            if pos == second {
                allow_second_rx.recv_timeout(Duration::from_secs(5))?;
                terrain_done_tx.send(())?;
            }
            Ok(Some(terrain(pos)))
        },
        move |pos, retry| {
            assert!(!retry);
            if pos == first {
                entity_started_tx.send(())?;
                allow_second_tx.send(())?;
                release_rx.recv_timeout(Duration::from_secs(5))?;
            }
            Ok((SavedEntityData::Empty, None))
        },
    )
    .unwrap();
    let mut session = session();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        pump(&mut streamer, &mut session);
        if entity_started_rx.try_recv().is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "entity read never started");
    }
    terrain_done_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    assert!(!session.has_resident_or_parked_chunk(first));
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        pump(&mut streamer, &mut session);
        if [first, second]
            .into_iter()
            .all(|pos| session.has_resident_or_parked_chunk(pos))
        {
            break;
        }
        assert!(Instant::now() < deadline, "joined chunks did not attach");
    }
    for pos in [first, second] {
        assert!(matches!(
            session.saved_entity_chunk(pos),
            Some(SavedEntityData::Empty)
        ));
        assert!(matches!(
            session.saved_poi_chunk(pos),
            Some(SavedPoiData::Missing)
        ));
    }
}

#[test]
fn unavailable_entity_sidecar_is_retried_without_losing_terrain() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    let positions = other_targets(1);
    let target = positions[0];
    let missing = positions.into_iter().skip(1).collect();
    let calls = Arc::new(AtomicUsize::new(0));
    let sidecar_calls = Arc::clone(&calls);
    let mut streamer = ChunkStreamer::with_split_entity_source(
        1,
        missing,
        move |pos, retry| {
            assert_eq!(pos, target);
            assert!(!retry);
            Ok(Some(terrain(pos)))
        },
        move |pos, retry| {
            assert_eq!(pos, target);
            let previous = sidecar_calls.fetch_add(1, AtomicOrdering::SeqCst);
            match previous {
                0 => {
                    assert!(!retry);
                    Ok((SavedEntityData::Unavailable, None))
                }
                1 => {
                    assert!(retry);
                    Ok((SavedEntityData::Empty, Some(SavedPoiData::Missing)))
                }
                _ => panic!("unexpected extra entity read"),
            }
        },
    )
    .unwrap();
    let mut session = session();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        pump(&mut streamer, &mut session);
        if streamer.entity_retry.contains_key(&target) {
            break;
        }
        assert!(Instant::now() < deadline, "entity retry was not scheduled");
    }
    assert!(session.has_resident_or_parked_chunk(target));
    assert!(matches!(
        session.saved_entity_chunk(target),
        Some(SavedEntityData::Unavailable)
    ));
    streamer.entity_retry.get_mut(&target).unwrap().0 = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        pump(&mut streamer, &mut session);
        if matches!(
            session.saved_entity_chunk(target),
            Some(SavedEntityData::Empty)
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "entity retry did not attach");
    }
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
}

#[test]
fn slow_entity_reader_applies_backpressure_to_terrain_reads() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut first = true;
    let mut streamer = ChunkStreamer::with_split_entity_source(
        3,
        BTreeSet::new(),
        move |pos, retry| {
            assert!(!retry);
            Ok(Some(terrain(pos)))
        },
        move |_, retry| {
            assert!(!retry);
            if first {
                first = false;
                started_tx.send(())?;
                release_rx.recv_timeout(Duration::from_secs(5))?;
            }
            Ok((SavedEntityData::Empty, None))
        },
    )
    .unwrap();
    let mut session = session();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut started = false;
    loop {
        pump(&mut streamer, &mut session);
        started |= started_rx.try_recv().is_ok();
        if started && streamer.entity_reader.as_ref().unwrap().deferred.is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "entity backlog did not fill");
    }
    let pending = streamer.pending.len();
    for _ in 0..30 {
        pump(&mut streamer, &mut session);
    }
    assert_eq!(streamer.pending.len(), pending);
    assert!(
        pending <= 20,
        "unexpected unbounded read backlog: {pending}"
    );
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while streamer.entity_reader.as_ref().unwrap().deferred.is_some() {
        pump(&mut streamer, &mut session);
        assert!(Instant::now() < deadline, "entity backlog did not resume");
    }
}

#[cfg(windows)]
#[test]
fn writer_between_terrain_and_entity_reads_discards_the_old_pair() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    let (_directory, reader) = tests::locked_world_fixture();
    let guard = reader.session_guard().unwrap();
    let positions = other_targets(1);
    let target = positions[0];
    let missing = positions.into_iter().skip(1).collect();
    let terrain_count = Arc::new(AtomicUsize::new(0));
    let entity_count = Arc::new(AtomicUsize::new(0));
    let terrain_calls = Arc::clone(&terrain_count);
    let entity_calls = Arc::clone(&entity_count);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut streamer = ChunkStreamer::with_split_entity_source(
        1,
        missing,
        move |pos, retry| {
            assert!(!retry);
            if pos != target {
                return Ok(None);
            }
            let marker = terrain_calls.fetch_add(1, AtomicOrdering::SeqCst) as u8 + 1;
            let mut payload = terrain(pos);
            payload
                .world
                .as_mut()
                .unwrap()
                .remember_saved_chunk_source(pos, [marker; 32]);
            Ok(Some(payload))
        },
        move |pos, retry| {
            assert_eq!(pos, target);
            assert!(!retry);
            if entity_calls.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                started_tx.send(())?;
                release_rx.recv_timeout(Duration::from_secs(5))?;
            }
            Ok((SavedEntityData::Empty, None))
        },
    )
    .unwrap();
    streamer.observed_epoch = Some(guard.read_stamp().unwrap().epoch());
    streamer._world_guard = Some(guard.clone());
    let mut session = session();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        pump(&mut streamer, &mut session);
        if started_rx.try_recv().is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "entity read never started");
    }
    drop(guard.acquire_write().unwrap());
    assert!(!session.has_resident_or_parked_chunk(target));
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        pump(&mut streamer, &mut session);
        if session.has_resident_or_parked_chunk(target) {
            break;
        }
        assert!(Instant::now() < deadline, "stale pair was not retried");
    }
    assert!(terrain_count.load(AtomicOrdering::SeqCst) >= 2);
    assert!(entity_count.load(AtomicOrdering::SeqCst) >= 2);
    let source = session
        .snapshot()
        .world
        .loaded()
        .unwrap()
        .saved_chunk_source(target);
    assert!(source.is_some());
    assert_ne!(source, Some([1; 32]));
}
