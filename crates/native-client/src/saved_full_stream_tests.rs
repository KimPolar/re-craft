use std::time::{Duration, Instant};

use super::*;
use native_persistence::chunk_tickets::TicketKind;
use native_session::{
    GameSession,
    distance_updates::{DistanceUpdateDriver, DistanceUpdates},
    loading_chunks::{LoadingLevelChange, unloaded_level},
    simulation_player::PlayerSimulation,
    simulation_tickets::SimulationTickets,
    ticking_preparation::{FullFutureResult, ticking_dependencies},
};

#[test]
fn cancelled_reads_do_not_block_current_requests() -> Result<()> {
    use flate2::{Compression, write::GzEncoder};
    use native_persistence::nbt::{NamedTag, Tag};
    use std::io::Write;

    const TEST_QUEUE_LEN: usize = 8;
    const WAIT: Duration = Duration::from_secs(30);

    let world = tempfile::tempdir()?;
    let level = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![(
            "Data".into(),
            Tag::Compound(vec![("DataVersion".into(), Tag::Int(5023))]),
        )]),
    };
    let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(&nbt::write(&level)?)?;
    std::fs::write(world.path().join("level.dat"), compressed.finish()?)?;
    let reader = WorldReader::open_for_session(world.path(), DimensionId::parse("overworld")?)?;
    let stamp = reader
        .session_guard()
        .context("test world lock missing")?
        .read_stamp()?;
    let center = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new()?;
    let mut identities = std::collections::BTreeMap::new();
    for position in ticking_dependencies(center) {
        let level = if position == center { 32 } else { 33 };
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level,
            })?
            .context("holder was not created")?;
        identities.insert(position, (identity, level));
    }
    for &(identity, _) in identities.values() {
        holders.update_highest_allowed_status(identity)?;
    }
    holders.update_futures(identities[&center].0)?;
    let mut generation = Vec::new();
    while let Some(request) = holders.next_generation_request() {
        generation.push(request);
    }
    ensure!(
        generation.len() == TEST_QUEUE_LEN + 1,
        "unexpected request count"
    );
    let (request_sender, requests) = mpsc::sync_channel(TEST_QUEUE_LEN);
    let (reply_sender, replies) = mpsc::channel();
    let (observed_sender, observed) = mpsc::channel();
    let (started_sender, started) = mpsc::sync_channel(1);
    let (release_sender, release) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        serve_reads(requests, reply_sender, &AtomicBool::new(false), |request| {
            observed_sender.send(request.id).unwrap();
            if request.id == 0 {
                started_sender.send(()).unwrap();
                release.recv_timeout(WAIT).unwrap();
            }
            Some(ReadResult::Missing)
        });
    });
    request_sender.send(ReadRequest {
        id: 0,
        position: generation[0].position(),
        stamp: stamp.clone(),
        permit: generation[0].read_permit(),
    })?;
    started.recv_timeout(WAIT)?;
    for id in 1..=TEST_QUEUE_LEN as u64 {
        request_sender.send(ReadRequest {
            id,
            position: generation[id as usize].position(),
            stamp: stamp.clone(),
            permit: generation[id as usize].read_permit(),
        })?;
    }
    // The first read is already running. Half the queued requests are
    // cancelled while the worker is held, before the current requests run.
    for index in [0, 1, 3, 5, 7] {
        let position = generation[index].position();
        let (identity, previous) = identities[&position];
        holders.schedule(LoadingLevelChange {
            position,
            previous,
            level: 34,
        })?;
        holders.update_highest_allowed_status(identity)?;
        holders.update_futures(identity)?;
        assert!(!generation[index].read_permit().is_active());
    }
    release_sender.send(())?;
    drop(request_sender);
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("reader panicked"))?;
    assert_eq!(observed.try_iter().collect::<Vec<_>>(), [0, 2, 4, 6, 8]);
    assert_eq!(
        replies.try_iter().map(|reply| reply.id).collect::<Vec<_>>(),
        [2, 4, 6, 8]
    );
    Ok(())
}

fn take_read_request(
    bridge: &mut SavedFullStream,
    holders: &mut LoadingHolders,
    streamer: &mut ChunkStreamer,
    session: &mut LoadedSession,
    requests: &Receiver<ReadRequest>,
    wanted: u64,
) -> Result<ReadRequest> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        while let Ok(request) = requests.try_recv() {
            if request.id == wanted {
                return Ok(request);
            }
        }
        bridge.service(holders, streamer, session)?;
        ensure!(Instant::now() < deadline, "saved FULL request timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
#[ignore = "requires a private generated 26.3 world with a FULL chunk at 20,20"]
fn late_saved_read_does_not_complete_repromoted_holder() -> Result<()> {
    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("saved-holder-repromotion-")
        .tempdir_in(&root)?;
    let path = copy.path().join("world");
    crate::generated_save_integration_tests::copy_private_world(&fixture, &path)?;
    let game = match std::env::var_os("MINECRAFT_DIR") {
        Some(path) => PathBuf::from(path),
        None => native_resources::default_minecraft_dir()?,
    };
    let dimension = DimensionId::parse("overworld")?;
    let center = ChunkPos { x: 20, z: 20 };
    let mut reader = WorldReader::open_for_session(&path, dimension.clone())?;
    let chunk = reader
        .read_chunk(center.x, center.z)?
        .filter(|chunk| chunk.is_full())
        .context("fixture FULL chunk missing")?;
    let source = nbt::fingerprint(&chunk.document)?;
    let lock = reader.session_guard().context("test world lock missing")?;
    let options = crate::ViewOptions {
        dimension: None,
        chunk: Some((center.x, center.z)),
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        ..
    } = *prepared;
    let mut player = PlayerSimulation::new(SimulationTickets::with_loading_tracker(), 2);
    player.add_ticket(center, TicketKind::Forced, 32);
    let mut updates = DistanceUpdates::default();
    let mut holders = LoadingHolders::new()?;
    while updates.run(&mut player, &mut holders)? {}
    let mut bridge = SavedFullStream::start(path, dimension, lock, &session, &holders)?;

    // Drive the real stream and session with controlled replies so the old
    // disk result can be delivered precisely after demotion and promotion.
    let (request_sender, requests) = mpsc::sync_channel(READER_QUEUE);
    let (replies, reply_receiver) = mpsc::channel();
    bridge.requests = Some(request_sender);
    bridge.replies = reply_receiver;
    bridge.service(&mut holders, &mut streamer, &mut session)?;
    let old = bridge
        .pending
        .iter()
        .find(|entry| entry.request.position() == center)
        .context("original holder request missing")?;
    assert!(holders.generation_request_needed(&old.request)?);
    let old_id = old.id;
    let old_read = take_read_request(
        &mut bridge,
        &mut holders,
        &mut streamer,
        &mut session,
        &requests,
        old_id,
    )?;
    assert_eq!(old_read.position, center);

    assert!(player.remove_ticket(center, TicketKind::Forced, 32));
    while updates.run(&mut player, &mut holders)? {}
    assert!(old_read.abandoned());
    player.add_ticket(center, TicketKind::Forced, 32);
    while updates.run(&mut player, &mut holders)? {}
    assert!(old_read.abandoned());
    let old = bridge
        .pending
        .iter()
        .find(|entry| entry.id == old_id)
        .context("original read disappeared before delivery")?;
    assert!(!holders.generation_request_needed(&old.request)?);
    replies.send(ReadReply {
        id: old_read.id,
        result: ReadResult::Full(source),
    })?;
    bridge.service(&mut holders, &mut streamer, &mut session)?;
    assert!(old_read.abandoned());
    assert_ne!(holders.full_result(center), Some(FullFutureResult::Full));
    assert_eq!(holders.saved_full_source(center, &bridge.stamp), None);

    let current = bridge
        .pending
        .iter()
        .find(|entry| entry.request.position() == center)
        .context("replacement holder request missing")?;
    assert_ne!(current.id, old_id);
    assert!(holders.generation_request_needed(&current.request)?);
    let current_id = current.id;
    let current_read = take_read_request(
        &mut bridge,
        &mut holders,
        &mut streamer,
        &mut session,
        &requests,
        current_id,
    )?;
    assert_eq!(current_read.position, center);
    assert!(!current_read.abandoned());
    replies.send(ReadReply {
        id: current_read.id,
        result: ReadResult::Full(source),
    })?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        bridge.service(&mut holders, &mut streamer, &mut session)?;
        if holders.full_result(center) == Some(FullFutureResult::Full) {
            break;
        }
        session.update(Duration::from_millis(50));
        ensure!(Instant::now() < deadline, "replacement FULL read timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        holders.saved_full_source(center, &bridge.stamp),
        Some(source)
    );
    bridge.return_pending(&mut holders)?;
    Ok(())
}
