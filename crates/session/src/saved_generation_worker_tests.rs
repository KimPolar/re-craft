use std::{
    collections::BTreeMap,
    io::Write,
    time::{Duration, Instant},
};

use flate2::{Compression, write::GzEncoder};
use glam::{IVec3, Vec3};
use native_persistence::nbt::{NamedTag, Tag};
use native_world::loaded::{Chunk, World};

use super::*;
use crate::{
    GameSession, PlayerPose, PlayerState,
    distance_updates::DistanceUpdateDriver,
    loaded::BuildBounds,
    loading_chunks::{LoadingLevelChange, unloaded_level},
    loading_holders::{GenerationRequest, GenerationStepState},
};

const CENTER: ChunkPos = ChunkPos { x: 0, z: 0 };

struct Fixture {
    directory: tempfile::TempDir,
    dimension: DimensionId,
    guard: WorldSessionGuard,
    session: LoadedSession,
    source: Option<[u8; 32]>,
}

fn chunk_world(source: Option<[u8; 32]>) -> World {
    let mut world = World::new("minecraft:overworld");
    world.chunks.insert(
        CENTER,
        Arc::new(Chunk {
            position: CENTER,
            status: Some("minecraft:full".into()),
            block_light_correct: false,
            sections: BTreeMap::new(),
        }),
    );
    if let Some(source) = source {
        world.remember_saved_chunk_source(CENTER, source);
    }
    world
}

fn make_session(world: World, guard: &WorldSessionGuard) -> Result<LoadedSession> {
    let player = PlayerState {
        position: Vec3::new(8.5, 1.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: PlayerPose::Standing,
    };
    let mut session = LoadedSession::new(
        world,
        IVec3::ZERO,
        BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .map_err(anyhow::Error::msg)?;
    session.bind_saved_world_session(guard.clone())?;
    Ok(session)
}

fn fixture(status: Option<&str>, attached: bool) -> Result<Fixture> {
    let directory = tempfile::tempdir()?;
    let level = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![(
            "Data".into(),
            Tag::Compound(vec![("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION))]),
        )]),
    };
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(&nbt::write(&level)?)?;
    std::fs::write(directory.path().join("level.dat"), gzip.finish()?)?;
    let dimension = DimensionId::parse("overworld")?;
    let source = if let Some(status) = status {
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(CENTER.x)),
                ("zPos".into(), Tag::Int(CENTER.z)),
                ("Status".into(), Tag::String(status.into())),
            ]),
        };
        let bytes = nbt::write(&document)?;
        ensure!(bytes.len() + 5 <= 4096, "fixture chunk is too large");
        let region = directory
            .path()
            .join("dimensions/minecraft/overworld/region");
        std::fs::create_dir_all(&region)?;
        let mut file = vec![0_u8; 3 * 4096];
        file[..4].copy_from_slice(&((2_u32 << 8) | 1).to_be_bytes());
        file[8192..8196].copy_from_slice(&((bytes.len() + 1) as u32).to_be_bytes());
        file[8196] = 3;
        file[8197..8197 + bytes.len()].copy_from_slice(&bytes);
        std::fs::write(region.join("r.0.0.mca"), file)?;
        Some(nbt::fingerprint(&document)?)
    } else {
        None
    };
    let reader = WorldReader::open_for_session(directory.path(), dimension.clone())?;
    let guard = reader.session_guard().context("test world is not locked")?;
    let world = if attached {
        chunk_world(source)
    } else {
        World::new("minecraft:overworld")
    };
    let session = make_session(world, &guard)?;
    Ok(Fixture {
        directory,
        dimension,
        guard,
        session,
        source,
    })
}

fn prepare() -> Result<(LoadingHolders, GenerationTaskRunner)> {
    prepare_at(CENTER)
}

fn prepare_at(position: ChunkPos) -> Result<(LoadingHolders, GenerationTaskRunner)> {
    prepare_target(position, GenerationStage::Empty)
}

fn prepare_target(
    position: ChunkPos,
    target: GenerationStage,
) -> Result<(LoadingHolders, GenerationTaskRunner)> {
    let mut holders = LoadingHolders::new()?;
    let radius = target.accumulated().len().saturating_sub(1) as i32;
    for x in -radius..=radius {
        for z in -radius..=radius {
            let identity = holders
                .schedule(LoadingLevelChange {
                    position: ChunkPos {
                        x: position.x + x,
                        z: position.z + z,
                    },
                    previous: unloaded_level(),
                    level: 33,
                })?
                .context("holder missing")?;
            holders.update_highest_allowed_status(identity)?;
        }
    }
    holders.request_generation_stage(position, GenerationStage::Empty)?;
    if target != GenerationStage::Empty {
        holders.request_generation_stage(position, target)?;
    }
    let Some(GenerationRequest::Stage(request)) = holders.next_generation_work() else {
        anyhow::bail!("EMPTY task missing")
    };
    Ok((holders, GenerationTaskRunner::new(request)))
}

fn start(fixture: &Fixture, holders: &LoadingHolders) -> Result<SavedGenerationWorker> {
    SavedGenerationWorker::start(
        fixture.directory.path().to_path_buf(),
        fixture.dimension.clone(),
        fixture.guard.clone(),
        &fixture.session,
        holders,
    )
}

fn wait_until(
    worker: &mut SavedGenerationWorker,
    holders: &mut LoadingHolders,
    session: &LoadedSession,
    mut condition: impl FnMut(&SavedGenerationWorker) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition(worker) {
        worker.service(holders, session, 16)?;
        ensure!(Instant::now() < deadline, "saved EMPTY read timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

#[test]
fn saved_empty_waits_for_the_same_live_chunk_before_publishing() -> Result<()> {
    let mut fixture = fixture(Some("minecraft:full"), false)?;
    let (mut holders, mut task) = prepare()?;
    let mut worker = start(&fixture, &holders)?;
    let GenerationTaskPoll::Waiting { watch, .. } =
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?
    else {
        anyhow::bail!("EMPTY did not wait for the disk read")
    };
    wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
        worker
            .pending
            .values()
            .any(|pending| matches!(pending.state, PendingState::AwaitingAttachment(_)))
    })?;
    assert_eq!(watch.state(), GenerationStepState::Pending);
    assert_eq!(
        holders
            .request_generation_stage(CENTER, GenerationStage::Empty)?
            .unwrap()
            .result,
        None
    );

    let stamp = fixture.guard.read_stamp()?;
    fixture.session.queue_streamed_chunk(
        CENTER,
        Some(chunk_world(fixture.source)),
        None,
        None,
        None,
        Some(stamp),
    );
    fixture.session.update(Duration::from_millis(50));
    wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
        worker.pending.is_empty()
    })?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert_eq!(
        worker
            .with_completed_saved_source(&holders, &fixture.session, CENTER, nbt::fingerprint)?
            .transpose()?,
        fixture.source
    );
    assert_eq!(
        worker.scan_completed_saved_starts(&holders, &fixture.session, CENTER, &BTreeSet::new())?,
        Some(StructureStorageScan::NoStarts)
    );
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    assert_eq!(
        holders
            .request_generation_stage(CENTER, GenerationStage::Empty)?
            .unwrap()
            .result,
        Some(GenerationFutureResult::ImposterProtoChunk)
    );
    let other = make_session(chunk_world(fixture.source), &fixture.guard)?;
    assert!(
        worker
            .with_completed_saved_source(&holders, &other, CENTER, |_| ())
            .is_err()
    );
    drop(fixture.guard.acquire_write()?);
    assert!(
        worker
            .with_completed_saved_source(&holders, &fixture.session, CENTER, |_| ())
            .is_err()
    );
    Ok(())
}

#[test]
fn cancelled_saved_empty_drains_before_its_holder_is_retired() -> Result<()> {
    let fixture = fixture(Some("minecraft:full"), true)?;
    let (mut holders, mut task) = prepare()?;
    let mut worker = start(&fixture, &holders)?;
    let GenerationTaskPoll::Waiting { watch, .. } =
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?
    else {
        anyhow::bail!("EMPTY did not start")
    };
    let identity = holders
        .schedule(LoadingLevelChange {
            position: CENTER,
            previous: 33,
            level: unloaded_level(),
        })?
        .context("demoted holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    assert!(holders.retire_unloaded_holder(CENTER).is_err());
    assert_eq!(watch.state(), GenerationStepState::Pending);
    wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
        worker.pending.is_empty()
    })?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Finished { cancelled: true }
    ));
    assert!(holders.retire_unloaded_holder(CENTER)?);
    assert!(
        worker
            .with_completed_saved_source(&holders, &fixture.session, CENTER, |_| ())?
            .is_none()
    );
    assert!(
        worker
            .scan_completed_saved_starts(&holders, &fixture.session, CENTER, &BTreeSet::new())?
            .is_none()
    );
    worker.service(&mut holders, &fixture.session, 16)?;
    assert!(worker.completed.is_empty());
    Ok(())
}

#[test]
fn repromoted_holder_shares_the_started_saved_empty_read() -> Result<()> {
    let fixture = fixture(Some("minecraft:full"), true)?;
    let (mut holders, mut first) = prepare()?;
    let mut worker = start(&fixture, &holders)?;
    let GenerationTaskPoll::Waiting {
        watch: first_watch, ..
    } = worker.poll_through_empty(&mut first, &mut holders, &fixture.session, 8)?
    else {
        anyhow::bail!("first EMPTY did not start")
    };
    let identity = holders
        .schedule(LoadingLevelChange {
            position: CENTER,
            previous: 33,
            level: unloaded_level(),
        })?
        .context("demoted holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    holders.schedule(LoadingLevelChange {
        position: CENTER,
        previous: unloaded_level(),
        level: 33,
    })?;
    holders.update_highest_allowed_status(identity)?;
    holders.request_generation_stage(CENTER, GenerationStage::Empty)?;
    let Some(GenerationRequest::Stage(request)) = holders.next_generation_work() else {
        anyhow::bail!("replacement EMPTY task missing")
    };
    let mut second = GenerationTaskRunner::new(request);
    let GenerationTaskPoll::Waiting {
        watch: shared_watch,
        ..
    } = worker.poll_through_empty(&mut second, &mut holders, &fixture.session, 8)?
    else {
        anyhow::bail!("replacement did not share the read")
    };
    assert_eq!(worker.pending.len(), 1);
    wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
        worker.pending.is_empty()
    })?;
    assert_eq!(first_watch.state(), GenerationStepState::Success);
    assert_eq!(shared_watch.state(), GenerationStepState::Success);
    assert!(matches!(
        worker.poll_through_empty(&mut first, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Finished { cancelled: true }
    ));
    assert!(matches!(
        worker.poll_through_empty(&mut second, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    Ok(())
}

#[test]
fn a_new_holder_cannot_reuse_an_old_holders_saved_empty_result() -> Result<()> {
    let fixture = fixture(Some("minecraft:full"), true)?;
    let (mut holders, mut first) = prepare()?;
    let mut worker = start(&fixture, &holders)?;
    worker.poll_through_empty(&mut first, &mut holders, &fixture.session, 8)?;
    wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
        worker.pending.is_empty()
    })?;
    assert!(matches!(
        worker.poll_through_empty(&mut first, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    let identity = holders
        .schedule(LoadingLevelChange {
            position: CENTER,
            previous: 33,
            level: unloaded_level(),
        })?
        .context("demoted holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    assert!(holders.retire_unloaded_holder(CENTER)?);
    let identity = holders
        .schedule(LoadingLevelChange {
            position: CENTER,
            previous: unloaded_level(),
            level: 33,
        })?
        .context("new holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    holders.request_generation_stage(CENTER, GenerationStage::Empty)?;
    let Some(GenerationRequest::Stage(request)) = holders.next_generation_work() else {
        anyhow::bail!("new holder task missing")
    };
    let mut second = GenerationTaskRunner::new(request);
    let GenerationTaskPoll::Waiting { watch, .. } =
        worker.poll_through_empty(&mut second, &mut holders, &fixture.session, 8)?
    else {
        anyhow::bail!("new holder reused the old result")
    };
    assert_eq!(watch.state(), GenerationStepState::Pending);
    assert_eq!(worker.pending.len(), 1);
    wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
        worker.pending.is_empty()
    })?;
    assert!(matches!(
        worker.poll_through_empty(&mut second, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    Ok(())
}

#[test]
fn saved_empty_rejects_missing_incomplete_and_mismatched_sources() -> Result<()> {
    for (status, wrong_source) in [
        (None, false),
        (Some("minecraft:biomes"), false),
        (Some("minecraft:full"), true),
    ] {
        let mut fixture = fixture(status, true)?;
        if wrong_source {
            fixture.session = make_session(chunk_world(Some([7; 32])), &fixture.guard)?;
        }
        let (mut holders, mut task) = prepare()?;
        let mut worker = start(&fixture, &holders)?;
        let GenerationTaskPoll::Waiting { watch, .. } =
            worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?
        else {
            anyhow::bail!("EMPTY did not start")
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if worker.service(&mut holders, &fixture.session, 16).is_err() {
                break;
            }
            ensure!(Instant::now() < deadline, "invalid source did not fail");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(watch.state(), GenerationStepState::Exceptional);
        assert_eq!(
            holders
                .request_generation_stage(CENTER, GenerationStage::Empty)?
                .unwrap()
                .result,
            None
        );
    }
    Ok(())
}

#[test]
fn saved_empty_rejects_another_live_session_or_holder_coordinator() -> Result<()> {
    let fixture = fixture(Some("minecraft:full"), true)?;
    let (mut holders, mut task) = prepare()?;
    let mut worker = start(&fixture, &holders)?;
    let other_session = make_session(chunk_world(fixture.source), &fixture.guard)?;
    assert!(
        worker
            .poll_through_empty(&mut task, &mut holders, &other_session, 8)
            .is_err()
    );
    let mut other_holders = LoadingHolders::new()?;
    assert!(
        worker
            .service(&mut other_holders, &fixture.session, 8)
            .is_err()
    );
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Waiting { .. }
    ));
    drop(fixture.guard.acquire_write()?);
    assert!(worker.service(&mut holders, &fixture.session, 8).is_err());
    Ok(())
}

#[test]
fn saved_empty_backpressures_before_its_pending_queue_grows_unbounded() -> Result<()> {
    let fixture = fixture(Some("minecraft:full"), true)?;
    let mut holders = LoadingHolders::new()?;
    for x in 0..=MAX_PENDING as i32 {
        let position = ChunkPos { x, z: 0 };
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level: 33,
            })?
            .context("holder missing")?;
        holders.update_highest_allowed_status(identity)?;
        holders.request_generation_stage(position, GenerationStage::Empty)?;
    }
    let mut worker = start(&fixture, &holders)?;
    let mut tasks = Vec::new();
    for index in 0..=MAX_PENDING {
        let Some(GenerationRequest::Stage(request)) = holders.next_generation_work() else {
            anyhow::bail!("EMPTY task missing")
        };
        let mut task = GenerationTaskRunner::new(request);
        let result = worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?;
        if index < MAX_PENDING {
            assert!(matches!(result, GenerationTaskPoll::Waiting { .. }));
        } else {
            assert!(matches!(result, GenerationTaskPoll::Yielded));
        }
        tasks.push(task);
    }
    assert_eq!(worker.pending.len(), MAX_PENDING);
    assert_eq!(tasks.len(), MAX_PENDING + 1);
    Ok(())
}

#[test]
fn saved_empty_does_not_dispatch_unsupported_later_stages() -> Result<()> {
    let fixture = fixture(Some("minecraft:full"), true)?;
    let mut holders = LoadingHolders::new()?;
    let identity = holders
        .schedule(LoadingLevelChange {
            position: CENTER,
            previous: unloaded_level(),
            level: 33,
        })?
        .context("holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    holders.request_generation_stage(CENTER, GenerationStage::StructureStarts)?;
    let Some(GenerationRequest::Stage(request)) = holders.next_generation_work() else {
        anyhow::bail!("structure task missing")
    };
    let mut task = GenerationTaskRunner::new(request);
    let mut worker = start(&fixture, &holders)?;
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Waiting {
            stage: GenerationStage::Empty,
            ..
        }
    ));
    wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
        worker.pending.is_empty()
    })?;
    for _ in 0..2 {
        assert!(matches!(
            worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?,
            GenerationTaskPoll::StageBoundary {
                next: GenerationStage::StructureStarts
            }
        ));
    }
    assert_eq!(task.target(), Some(GenerationStage::StructureStarts));
    assert!(worker.pending.is_empty());
    assert_eq!(
        holders
            .request_generation_stage(CENTER, GenerationStage::Empty)?
            .unwrap()
            .result,
        Some(GenerationFutureResult::ImposterProtoChunk)
    );
    assert_eq!(
        holders
            .request_generation_stage(CENTER, GenerationStage::StructureStarts)?
            .unwrap()
            .result,
        None
    );
    task.cancel()?;
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?,
        GenerationTaskPoll::Finished { cancelled: true }
    ));
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires a private generated 26.3 world with a FULL chunk at 20,20"]
fn saved_empty_reads_a_real_world_copy_and_uses_its_materialized_chunk() -> Result<()> {
    use native_resources::packs::{ResourceProvider, ResourceStack};

    let root = std::fs::canonicalize(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let source = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        source != root && source.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("saved-empty-")
        .tempdir_in(&root)?;
    std::fs::copy(source.join("level.dat"), copy.path().join("level.dat"))?;
    let region = std::path::Path::new("dimensions/minecraft/overworld/region/r.0.0.mca");
    let destination = copy.path().join(region);
    std::fs::create_dir_all(destination.parent().context("region parent missing")?)?;
    std::fs::copy(source.join(region), destination)?;

    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_for_session(copy.path(), dimension.clone())?;
    let guard = reader.session_guard().context("test world is not locked")?;
    let saved = native_persistence::world::ChunkPos { x: 20, z: 20 };
    let area = reader.read_area(saved, 1)?;
    ensure!(
        area.missing.is_empty()
            && area.chunks.len() == 9
            && area.chunks.values().all(|chunk| chunk.is_full()),
        "fixture needs nine FULL chunks"
    );
    let world = area.materialize(&dimension)?;
    let session = make_session(world, &guard)?;
    let position = ChunkPos {
        x: saved.x,
        z: saved.z,
    };
    let (mut holders, mut task) = prepare_target(position, GenerationStage::Full)?;
    let mut worker = SavedGenerationWorker::start(
        copy.path().to_path_buf(),
        dimension,
        guard,
        &session,
        &holders,
    )?;
    let GenerationTaskPoll::Waiting { watch, .. } =
        worker.poll_through_empty(&mut task, &mut holders, &session, 64)?
    else {
        anyhow::bail!("EMPTY did not wait for the real region read")
    };
    wait_until(&mut worker, &mut holders, &session, |worker| {
        worker.pending.is_empty()
    })?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert_eq!(worker.completed.len(), 9);
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .map(Ok)
        .unwrap_or_else(native_resources::default_minecraft_dir)?;
    let mut resources = ResourceStack::open(&game)?;
    let registry = resources
        .list_data("worldgen/structure")?
        .into_iter()
        .collect();
    for (saved_position, chunk) in &area.chunks {
        let position = ChunkPos {
            x: saved_position.x,
            z: saved_position.z,
        };
        let original = nbt::fingerprint(&chunk.document)?;
        assert_eq!(
            worker
                .with_completed_saved_source(&holders, &session, position, nbt::fingerprint)?
                .transpose()?,
            Some(original)
        );
        let expected = match scan_saved_starts(&chunk.document, &registry)? {
            Some(starts) => StructureStorageScan::Starts(starts),
            None => StructureStorageScan::NoStarts,
        };
        assert_eq!(
            worker.scan_completed_saved_starts(&holders, &session, position, &registry)?,
            Some(expected)
        );
    }
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &session, 64)?,
        GenerationTaskPoll::StageBoundary {
            next: GenerationStage::StructureStarts
        }
    ));
    assert_eq!(
        holders
            .request_generation_stage(position, GenerationStage::Empty)?
            .unwrap()
            .result,
        Some(GenerationFutureResult::ImposterProtoChunk)
    );
    task.cancel()?;
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &session, 64)?,
        GenerationTaskPoll::Finished { cancelled: true }
    ));
    Ok(())
}
