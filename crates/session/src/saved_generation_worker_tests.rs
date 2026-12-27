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

#[path = "saved_generation_light_tests.rs"]
mod light_tests;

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
    fixture_with_starts(status, attached, None)
}

fn fixture_with_starts(
    status: Option<&str>,
    attached: bool,
    starts: Option<Tag>,
) -> Result<Fixture> {
    fixture_with_sections(status, attached, starts, None)
}

fn fixture_with_sections(
    status: Option<&str>,
    attached: bool,
    starts: Option<Tag>,
    sections: Option<Tag>,
) -> Result<Fixture> {
    fixture_with_sections_and_lighting(status, attached, starts, sections, true)
}

fn fixture_with_sections_and_lighting(
    status: Option<&str>,
    attached: bool,
    starts: Option<Tag>,
    sections: Option<Tag>,
    light_on: bool,
) -> Result<Fixture> {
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
        let mut fields = vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            ("xPos".into(), Tag::Int(CENTER.x)),
            ("zPos".into(), Tag::Int(CENTER.z)),
            ("Status".into(), Tag::String(status.into())),
        ];
        if let Some(starts) = starts {
            fields.push((
                "structures".into(),
                Tag::Compound(vec![("starts".into(), starts)]),
            ));
        }
        if let Some(sections) = sections {
            fields.push(("sections".into(), sections));
            fields.push(("isLightOn".into(), Tag::Byte(i8::from(light_on))));
        }
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(fields),
        };
        let bytes = nbt::write(&document)?;
        let sectors = (bytes.len() + 5).div_ceil(4096);
        ensure!(sectors <= 255, "fixture chunk is too large");
        let region = directory
            .path()
            .join("dimensions/minecraft/overworld/region");
        std::fs::create_dir_all(&region)?;
        let mut file = vec![0_u8; (2 + sectors) * 4096];
        file[..4].copy_from_slice(&((2_u32 << 8) | sectors as u32).to_be_bytes());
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

fn structure_pack_settings(
    packs: &native_persistence::world::WorldDataPackSnapshot,
) -> native_resources::datapacks::DataPackSettings {
    native_resources::datapacks::DataPackSettings {
        enabled: packs.selection().enabled.clone(),
        disabled: packs.selection().disabled.clone(),
        enabled_features: packs.selection().enabled_features.clone(),
    }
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
            .any(|pending| matches!(pending.state, PendingState::ReadComplete(_)))
    })?;
    assert_eq!(watch.state(), GenerationStepState::Pending);
    assert_eq!(fixture.session.snapshot().tick, 0);
    assert_eq!(
        worker
            .with_ready_saved_chunk(&holders, &fixture.session, CENTER, |chunk, poi| {
                (
                    chunk.position.x,
                    chunk.position.z,
                    chunk.is_full(),
                    nbt::fingerprint(&chunk.document),
                    matches!(poi, SavedPoiData::Missing),
                )
            })?
            .map(|(x, z, full, fingerprint, missing)| (x, z, full, fingerprint.unwrap(), missing)),
        Some((CENTER.x, CENTER.z, true, fixture.source.unwrap(), true))
    );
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
    assert!(
        worker
            .with_ready_saved_chunk(&holders, &fixture.session, CENTER, |_, _| ())?
            .is_none()
    );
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
fn ready_saved_chunk_checks_queued_and_stale_stream_sources() -> Result<()> {
    for case in ["matching", "conflicting", "unverified", "stale"] {
        let mut fixture = fixture(Some("minecraft:full"), false)?;
        let old_stamp = fixture.guard.read_stamp()?;
        let fingerprint = if case == "conflicting" || case == "stale" {
            Some([7; 32])
        } else {
            fixture.source
        };
        fixture.session.queue_streamed_chunk(
            CENTER,
            Some(chunk_world(fingerprint)),
            None,
            None,
            None,
            (case != "unverified").then_some(old_stamp),
        );
        if case == "stale" {
            drop(fixture.guard.acquire_write()?);
        }
        let (mut holders, mut task) = prepare()?;
        let mut worker = start(&fixture, &holders)?;
        let GenerationTaskPoll::Waiting { watch, .. } =
            worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?
        else {
            anyhow::bail!("EMPTY did not start")
        };
        wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
            worker
                .pending
                .values()
                .any(|pending| matches!(pending.state, PendingState::ReadComplete(_)))
        })?;
        let ready = worker.with_ready_saved_chunk(&holders, &fixture.session, CENTER, |_, _| ());
        match case {
            "matching" | "stale" => assert!(ready?.is_some(), "{case}"),
            "conflicting" => assert!(ready.is_err()),
            "unverified" => assert!(ready?.is_none()),
            _ => unreachable!(),
        }
        assert_eq!(watch.state(), GenerationStepState::Pending);
        assert_eq!(fixture.session.snapshot().tick, 0);

        fixture.session.update(Duration::from_millis(50));
        if case == "conflicting" {
            assert!(worker.service(&mut holders, &fixture.session, 16).is_err());
            assert_eq!(watch.state(), GenerationStepState::Exceptional);
            continue;
        }
        if case == "stale" {
            assert!(
                fixture
                    .session
                    .take_stale_streamed_chunks()
                    .contains(&CENTER)
            );
            fixture.session.queue_streamed_chunk(
                CENTER,
                Some(chunk_world(fixture.source)),
                None,
                None,
                None,
                Some(fixture.guard.read_stamp()?),
            );
            fixture.session.update(Duration::from_millis(50));
        }
        wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
            worker.pending.is_empty()
        })?;
        assert_eq!(watch.state(), GenerationStepState::Success, "{case}");
    }
    Ok(())
}

#[test]
fn ready_saved_chunk_distinguishes_missing_present_and_unreadable_poi() -> Result<()> {
    for case in ["missing", "present", "unreadable"] {
        let mut fixture = fixture(Some("minecraft:full"), false)?;
        if case != "missing" {
            let _writer = fixture.guard.acquire_write()?;
            let poi_dir = fixture
                .directory
                .path()
                .join("dimensions/minecraft/overworld/poi");
            std::fs::create_dir_all(&poi_dir)?;
            let bytes = if case == "unreadable" {
                vec![1_u8, 2, 3]
            } else {
                let document = NamedTag {
                    name: "".into(),
                    value: Tag::Compound(vec![
                        ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                        ("Sections".into(), Tag::Compound(Vec::new())),
                    ]),
                };
                let payload = nbt::write(&document)?;
                let mut region = vec![0_u8; 3 * 4096];
                region[..4].copy_from_slice(&((2_u32 << 8) | 1).to_be_bytes());
                region[8192..8196].copy_from_slice(&((payload.len() + 1) as u32).to_be_bytes());
                region[8196] = 3;
                region[8197..8197 + payload.len()].copy_from_slice(&payload);
                region
            };
            std::fs::write(poi_dir.join("r.0.0.mca"), bytes)?;
        }
        let (mut holders, mut task) = prepare()?;
        let mut worker = start(&fixture, &holders)?;
        let GenerationTaskPoll::Waiting { watch, .. } =
            worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 8)?
        else {
            anyhow::bail!("EMPTY did not start")
        };
        wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
            worker
                .pending
                .values()
                .any(|pending| matches!(pending.state, PendingState::ReadComplete(_)))
        })?;
        let kind = worker
            .with_ready_saved_chunk(&holders, &fixture.session, CENTER, |_, poi| match poi {
                SavedPoiData::Missing => "missing",
                SavedPoiData::Present(_) => "present",
                SavedPoiData::Unavailable => "unreadable",
            })?
            .context("decoded chunk not ready")?;
        assert_eq!(kind, case);
        assert_eq!(watch.state(), GenerationStepState::Pending);
        fixture.session.queue_streamed_chunk(
            CENTER,
            Some(chunk_world(fixture.source)),
            None,
            None,
            None,
            Some(fixture.guard.read_stamp()?),
        );
        fixture.session.update(Duration::from_millis(50));
        wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
            worker.pending.is_empty()
        })?;
        assert_eq!(watch.state(), GenerationStepState::Success);
    }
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

fn structure_task() -> Result<(
    Fixture,
    LoadingHolders,
    GenerationTaskRunner,
    SavedGenerationWorker,
    ResourceId,
)> {
    structure_task_target(GenerationStage::StructureStarts)
}

fn structure_task_target(
    target: GenerationStage,
) -> Result<(
    Fixture,
    LoadingHolders,
    GenerationTaskRunner,
    SavedGenerationWorker,
    ResourceId,
)> {
    use crate::worldgen::saved_structure_starts::{RestoredStructurePiece, RestoredStructureStart};
    use native_core::beardifier::{BoundingBox, TerrainAdjustment};

    let fixture = fixture(Some("minecraft:full"), true)?;
    let (mut holders, mut task) = prepare_target(CENTER, target)?;
    let mut worker = start(&fixture, &holders)?;
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 16)?,
        GenerationTaskPoll::Waiting {
            stage: GenerationStage::Empty,
            ..
        }
    ));
    wait_until(&mut worker, &mut holders, &fixture.session, |worker| {
        worker.pending.is_empty()
    })?;
    assert!(matches!(
        worker.poll_through_empty(&mut task, &mut holders, &fixture.session, 16)?,
        GenerationTaskPoll::StageBoundary {
            next: GenerationStage::StructureStarts
        }
    ));
    let id = ResourceId::parse("test:structure")?;
    let restored = RestoredStructureStart::Present {
        chunk: CENTER,
        references: 4,
        adjustment: TerrainAdjustment::None,
        pieces: vec![RestoredStructurePiece::BuriedTreasure(BoundingBox {
            min: [0, 0, 0],
            max: [0, 0, 0],
        })],
        original: Tag::Compound(Vec::new()),
    };
    worker.structures_enabled = true;
    worker
        .completed
        .get_mut(&CENTER)
        .context("saved EMPTY missing")?
        .source
        .structures = Some(Arc::new(LoadedStructureStarts::new(
        CENTER,
        BTreeMap::from([(id.clone(), restored)]),
    )));
    Ok((fixture, holders, task, worker, id))
}

fn saved_loading_trace() -> Result<Vec<String>> {
    use crate::ticking_preparation::TickingExecutorEvent;

    let (fixture, mut holders, mut task, mut worker, structure) =
        structure_task_target(GenerationStage::Features)?;
    let source = worker
        .completed
        .get(&CENTER)
        .context("saved source missing")?;
    let document = Arc::clone(&source.source.document);
    let starts = Arc::clone(
        source
            .source
            .structures
            .as_ref()
            .context("saved starts missing")?,
    );
    let GenerationTaskPoll::Waiting {
        stage: GenerationStage::StructureStarts,
        ..
    } = worker.poll_through_saved_features(&mut task, &mut holders, &fixture.session, 16)?
    else {
        anyhow::bail!("saved structure stage did not start")
    };
    assert_eq!(worker.service(&mut holders, &fixture.session, 16)?, 1);
    let Some(TickingExecutorEvent::StructureLoad(event)) = holders.peek_executor_event() else {
        anyhow::bail!("saved structure notification missing")
    };
    let stages = [
        GenerationStage::StructureReferences,
        GenerationStage::Biomes,
        GenerationStage::Terrain,
        GenerationStage::Features,
    ];
    let mut rows = Vec::new();
    let mut finished = false;
    for _ in 0..100 {
        let outcome =
            worker.poll_through_saved_features(&mut task, &mut holders, &fixture.session, 1)?;
        let before = rows.len();
        while rows.len() < stages.len()
            && holders.generation_stage_succeeded(CENTER, stages[rows.len()])
        {
            let stage = stages[rows.len()];
            let future = holders
                .request_generation_stage(CENTER, stage)?
                .context("stage future missing")?;
            assert_eq!(
                future.result,
                Some(GenerationFutureResult::ImposterProtoChunk)
            );
            let source = worker
                .completed
                .get(&CENTER)
                .context("saved source disappeared")?;
            let same_document = Arc::ptr_eq(&document, &source.source.document);
            let same_starts = Arc::ptr_eq(
                &starts,
                source
                    .source
                    .structures
                    .as_ref()
                    .context("saved starts disappeared")?,
            );
            let status = match source.source.document.value.get("Status") {
                Some(Tag::String(status)) if status.matches("minecraft:full") => "minecraft:full",
                _ => anyhow::bail!("saved status changed"),
            };
            rows.push(format!(
                "{}|{}|{}|{}|{}",
                stage.id(),
                future.result.is_some(),
                same_document,
                status,
                same_starts
            ));
        }
        ensure!(
            rows.len() - before <= 1,
            "one visit completed multiple loading stages"
        );
        assert!(worker.pending.is_empty());
        assert_eq!(
            holders.peek_executor_event(),
            Some(TickingExecutorEvent::StructureLoad(event))
        );
        match outcome {
            GenerationTaskPoll::Yielded => {}
            GenerationTaskPoll::Finished { cancelled: false } => {
                finished = true;
                break;
            }
            other => anyhow::bail!("unexpected saved loading result: {other:?}"),
        }
    }
    ensure!(
        finished && rows.len() == stages.len(),
        "saved loading did not finish"
    );
    assert!(!holders.generation_stage_succeeded(CENTER, GenerationStage::InitializeLight));
    fixture
        .session
        .dispatch_saved_structure_load(&mut holders, event)?;
    assert_eq!(
        holders
            .preparations_mut()
            .loaded_structures_for_test(fixture.session.generation_session_identity(), CENTER)?,
        Some(BTreeMap::from([(structure, 4)]))
    );
    Ok(rows)
}

#[test]
fn saved_full_loading_reuses_source_through_features() -> Result<()> {
    assert_eq!(
        saved_loading_trace()?,
        [
            "minecraft:structure_references|true|true|minecraft:full|true",
            "minecraft:biomes|true|true|minecraft:full|true",
            "minecraft:terrain|true|true|minecraft:full|true",
            "minecraft:features|true|true|minecraft:full|true",
        ]
    );
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn saved_full_loading_steps_match_java_26_3() -> Result<()> {
    let java = crate::worldgen::postprocessing_java_results(
        "SavedLoadingStepsOracle",
        include_str!("../tests/java/SavedLoadingStepsOracle.java"),
        &[],
    );
    assert_eq!(saved_loading_trace()?, java);
    Ok(())
}

#[test]
fn saved_loading_rejects_a_stale_world_before_the_next_stage() -> Result<()> {
    let (fixture, mut holders, mut task, mut worker, _) =
        structure_task_target(GenerationStage::Features)?;
    assert!(matches!(
        worker.poll_through_saved_features(&mut task, &mut holders, &fixture.session, 16)?,
        GenerationTaskPoll::Waiting {
            stage: GenerationStage::StructureStarts,
            ..
        }
    ));
    worker.service(&mut holders, &fixture.session, 16)?;
    drop(fixture.guard.acquire_write()?);
    assert!(
        worker
            .poll_through_saved_features(&mut task, &mut holders, &fixture.session, 16)
            .is_err()
    );
    assert!(!holders.generation_stage_succeeded(CENTER, GenerationStage::StructureReferences));
    Ok(())
}

#[test]
fn saved_structure_stage_finishes_before_its_main_executor_notification() -> Result<()> {
    use crate::ticking_preparation::TickingExecutorEvent;

    let (fixture, mut holders, mut task, mut worker, id) = structure_task()?;
    let GenerationTaskPoll::Waiting {
        watch,
        stage: GenerationStage::StructureStarts,
        ..
    } = worker.poll_through_structure_starts(&mut task, &mut holders, &fixture.session, 16)?
    else {
        anyhow::bail!("saved structure stage did not start")
    };
    assert_eq!(watch.state(), GenerationStepState::Pending);
    assert_eq!(holders.peek_executor_event(), None);
    assert_eq!(worker.service(&mut holders, &fixture.session, 16)?, 1);
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert!(matches!(
        worker.poll_through_structure_starts(&mut task, &mut holders, &fixture.session, 16)?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    let Some(TickingExecutorEvent::StructureLoad(event)) = holders.peek_executor_event() else {
        anyhow::bail!("saved structure notification missing")
    };
    assert_eq!(
        holders
            .preparations_mut()
            .loaded_structures_for_test(fixture.session.generation_session_identity(), CENTER)?,
        None
    );
    let other = make_session(chunk_world(fixture.source), &fixture.guard)?;
    assert!(
        other
            .dispatch_saved_structure_load(&mut holders, event)
            .is_err()
    );
    assert_eq!(
        holders.peek_executor_event(),
        Some(TickingExecutorEvent::StructureLoad(event))
    );
    fixture
        .session
        .dispatch_saved_structure_load(&mut holders, event)?;
    assert_eq!(
        holders
            .preparations_mut()
            .loaded_structures_for_test(fixture.session.generation_session_identity(), CENTER)?,
        Some(BTreeMap::from([(id, 4)]))
    );
    assert_eq!(holders.peek_executor_event(), None);
    Ok(())
}

#[test]
fn cancelled_saved_structure_task_still_delivers_started_notification() -> Result<()> {
    use crate::ticking_preparation::TickingExecutorEvent;

    let (mut fixture, mut holders, mut task, mut worker, id) = structure_task()?;
    let GenerationTaskPoll::Waiting { watch, .. } =
        worker.poll_through_structure_starts(&mut task, &mut holders, &fixture.session, 16)?
    else {
        anyhow::bail!("saved structure stage did not start")
    };
    task.cancel()?;
    fixture
        .session
        .queue_chunk_window(ChunkPos { x: 2, z: 0 }, 0);
    fixture.session.update(Duration::from_millis(50));
    assert!(!fixture.session.has_resident_or_parked_chunk(CENTER));
    worker.service(&mut holders, &fixture.session, 16)?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert!(matches!(
        worker.poll_through_structure_starts(&mut task, &mut holders, &fixture.session, 16)?,
        GenerationTaskPoll::Finished { cancelled: true }
    ));
    let Some(TickingExecutorEvent::StructureLoad(event)) = holders.peek_executor_event() else {
        anyhow::bail!("cancelled structure notification missing")
    };
    drop(worker);
    let old = holders
        .schedule(LoadingLevelChange {
            position: CENTER,
            previous: 33,
            level: unloaded_level(),
        })?
        .context("demoted holder missing")?;
    holders.update_highest_allowed_status(old)?;
    assert!(holders.retire_unloaded_holder(CENTER)?);
    let replacement = holders
        .schedule(LoadingLevelChange {
            position: CENTER,
            previous: unloaded_level(),
            level: 33,
        })?
        .context("replacement holder missing")?;
    holders.update_highest_allowed_status(replacement)?;
    assert_ne!(old.id, replacement.id);
    assert_eq!(
        holders.peek_executor_event(),
        Some(TickingExecutorEvent::StructureLoad(event))
    );
    fixture
        .session
        .dispatch_saved_structure_load(&mut holders, event)?;
    assert_eq!(
        holders
            .preparations_mut()
            .loaded_structures_for_test(fixture.session.generation_session_identity(), CENTER)?,
        Some(BTreeMap::from([(id, 4)]))
    );
    Ok(())
}

#[test]
fn saved_structure_stage_waits_when_the_executor_queue_is_full() -> Result<()> {
    use crate::ticking_preparation::TickingExecutorEvent;

    let (fixture, mut holders, mut task, mut worker, _) = structure_task()?;
    let empty = Arc::new(LoadedStructureStarts::new(CENTER, BTreeMap::new()));
    let mut queued = 0;
    while holders.preparations_mut().can_queue_structure_load() {
        holders.preparations_mut().queue_structure_load(
            fixture.session.generation_session_identity(),
            Arc::clone(&empty),
        )?;
        queued += 1;
        ensure!(queued <= 256, "structure queue did not apply its limit");
    }
    let GenerationTaskPoll::Waiting { watch, .. } =
        worker.poll_through_structure_starts(&mut task, &mut holders, &fixture.session, 16)?
    else {
        anyhow::bail!("saved structure stage did not start")
    };
    assert_eq!(worker.service(&mut holders, &fixture.session, 16)?, 0);
    assert_eq!(watch.state(), GenerationStepState::Pending);
    let Some(TickingExecutorEvent::StructureLoad(first)) = holders.peek_executor_event() else {
        anyhow::bail!("first structure notification is missing")
    };
    fixture
        .session
        .dispatch_saved_structure_load(&mut holders, first)?;
    assert_eq!(worker.service(&mut holders, &fixture.session, 16)?, 1);
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert!(matches!(
        worker.poll_through_structure_starts(&mut task, &mut holders, &fixture.session, 16)?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    Ok(())
}

#[test]
fn saved_structure_worker_rejects_different_session_pack_inputs() -> Result<()> {
    let mut fixture = fixture(Some("minecraft:full"), true)?;
    let reader = WorldReader::open_with_session(
        fixture.directory.path(),
        fixture.dimension.clone(),
        fixture.guard.clone(),
    )?;
    let packs = reader.capture_world_data_packs()?;
    let other = reader.capture_world_data_packs()?;
    let (holders, _) = prepare_target(CENTER, GenerationStage::StructureStarts)?;
    let resources =
        |snapshot: &native_persistence::world::WorldDataPackSnapshot| SavedStructureResources {
            minecraft_dir: fixture.directory.path().to_path_buf(),
            packs: Arc::clone(snapshot.packs()),
            selection: structure_pack_settings(snapshot),
        };
    assert!(
        SavedGenerationWorker::start_with_structures(
            fixture.directory.path().to_path_buf(),
            fixture.dimension.clone(),
            fixture.guard.clone(),
            &fixture.session,
            &holders,
            resources(&packs),
        )
        .is_err()
    );
    fixture.session.bind_world_data_packs(packs.clone())?;
    assert!(
        SavedGenerationWorker::start_with_structures(
            fixture.directory.path().to_path_buf(),
            fixture.dimension.clone(),
            fixture.guard.clone(),
            &fixture.session,
            &holders,
            resources(&other),
        )
        .is_err()
    );
    let mut wrong_selection = resources(&packs);
    wrong_selection
        .selection
        .enabled
        .push("file:different".into());
    assert!(
        SavedGenerationWorker::start_with_structures(
            fixture.directory.path().to_path_buf(),
            fixture.dimension.clone(),
            fixture.guard.clone(),
            &fixture.session,
            &holders,
            wrong_selection,
        )
        .is_err()
    );
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires installed Minecraft Java Edition 26.3"]
fn unsupported_saved_start_fails_without_publishing_a_structure_stage() -> Result<()> {
    let starts = Tag::Compound(vec![(
        "minecraft:recraft_unknown".into(),
        Tag::Compound(vec![(
            "id".into(),
            Tag::String("minecraft:recraft_unknown".into()),
        )]),
    )]);
    let mut fixture = fixture_with_starts(Some("minecraft:full"), true, Some(starts))?;
    let reader = WorldReader::open_with_session(
        fixture.directory.path(),
        fixture.dimension.clone(),
        fixture.guard.clone(),
    )?;
    let packs = reader.capture_world_data_packs()?;
    fixture.session.bind_world_data_packs(packs.clone())?;
    let (mut holders, mut task) = prepare_target(CENTER, GenerationStage::StructureStarts)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .map(Ok)
        .unwrap_or_else(native_resources::default_minecraft_dir)?;
    let mut worker = SavedGenerationWorker::start_with_structures(
        fixture.directory.path().to_path_buf(),
        fixture.dimension.clone(),
        fixture.guard.clone(),
        &fixture.session,
        &holders,
        SavedStructureResources {
            minecraft_dir: game,
            packs: Arc::clone(packs.packs()),
            selection: structure_pack_settings(&packs),
        },
    )?;
    let GenerationTaskPoll::Waiting { watch, .. } =
        worker.poll_through_structure_starts(&mut task, &mut holders, &fixture.session, 16)?
    else {
        anyhow::bail!("saved read did not start")
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let error = loop {
        match worker.service(&mut holders, &fixture.session, 16) {
            Err(error) => break error,
            Ok(_) => {
                ensure!(
                    Instant::now() < deadline,
                    "unsupported start was not rejected"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    };
    assert!(format!("{error:#}").contains("unknown saved structure minecraft:recraft_unknown"));
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert_eq!(holders.peek_executor_event(), None);
    assert!(
        worker
            .poll_through_structure_starts(&mut task, &mut holders, &fixture.session, 16)
            .is_err()
    );
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires Minecraft 26.3, Java 25 and a private world with FULL chunks and structures near 20,20"]
fn saved_empty_reads_a_real_world_copy_and_uses_its_materialized_chunk() -> Result<()> {
    use native_resources::packs::{ResourceProvider, ResourceStack};
    use native_world::loaded::SavedChunkStructureSource;

    let assert_structures = |world: &World, position: ChunkPos, document: &Tag| -> Result<()> {
        match (
            world.saved_chunk_structure_source(position),
            document.get("structures"),
        ) {
            (Some(SavedChunkStructureSource::Absent), None) => {}
            (
                Some(SavedChunkStructureSource::Encoded(bytes)),
                Some(expected @ Tag::Compound(_)),
            ) => {
                assert_eq!(
                    &nbt::read(bytes)?.value,
                    expected,
                    "structures at {position:?}"
                );
            }
            _ => anyhow::bail!("saved structures unavailable or differ at {position:?}"),
        }
        Ok(())
    };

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
    let packs = reader.capture_world_data_packs()?;
    let world = area.materialize(&dimension)?;
    let mut session = make_session(World::new("minecraft:overworld"), &guard)?;
    session.bind_world_data_packs(packs.clone())?;
    let (mut observation, _) = session.begin_terrain_observation()?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .map(Ok)
        .unwrap_or_else(native_resources::default_minecraft_dir)?;
    let position = ChunkPos {
        x: saved.x,
        z: saved.z,
    };
    let (mut holders, mut task) = prepare_target(position, GenerationStage::Full)?;
    let mut worker = SavedGenerationWorker::start_with_structures(
        copy.path().to_path_buf(),
        dimension.clone(),
        guard.clone(),
        &session,
        &holders,
        SavedStructureResources {
            minecraft_dir: game.clone(),
            packs: Arc::clone(packs.packs()),
            selection: structure_pack_settings(&packs),
        },
    )?;
    let GenerationTaskPoll::Waiting { watch, .. } =
        worker.poll_through_empty(&mut task, &mut holders, &session, 64)?
    else {
        anyhow::bail!("EMPTY did not wait for the real region read")
    };
    wait_until(&mut worker, &mut holders, &session, |worker| {
        worker.pending.len() == area.chunks.len()
            && worker
                .pending
                .values()
                .all(|pending| matches!(pending.state, PendingState::ReadComplete(_)))
    })?;
    assert_eq!(watch.state(), GenerationStepState::Pending);
    assert_eq!(session.snapshot().tick, 0);
    for (saved_position, expected) in &area.chunks {
        let position = ChunkPos {
            x: saved_position.x,
            z: saved_position.z,
        };
        let matches =
            worker.with_ready_saved_chunk(&holders, &session, position, |chunk, poi| {
                chunk.position == expected.position
                    && chunk.sections == expected.sections
                    && *chunk.document == *expected.document
                    && matches!(poi, SavedPoiData::Missing)
            })?;
        assert_eq!(matches, Some(true), "decoded source at {position:?}");
        assert_structures(&world, position, &expected.document.value)?;
        let expected_order: Vec<_> = expected.sections.iter().map(|section| section.y).collect();
        assert_eq!(
            world
                .saved_section_order(position)
                .map(|order| order.as_ref()),
            Some(expected_order.as_slice()),
            "materialized order at {position:?}"
        );
    }
    let stamp = guard.read_stamp()?;
    for saved_position in area.chunks.keys() {
        let position = ChunkPos {
            x: saved_position.x,
            z: saved_position.z,
        };
        session.queue_streamed_chunk(
            position,
            Some(world.clone()),
            None,
            None,
            None,
            Some(stamp.clone()),
        );
    }
    session.update(Duration::from_millis(50));
    let snapshot = session.snapshot();
    let attached = snapshot.world.loaded().context("loaded world missing")?;
    for (saved_position, chunk) in &area.chunks {
        let position = ChunkPos {
            x: saved_position.x,
            z: saved_position.z,
        };
        assert_structures(attached, position, &chunk.document.value)?;
    }
    let batch = session.take_terrain_events(&mut observation)?;
    let observed: BTreeMap<_, _> = batch
        .events()
        .iter()
        .filter_map(|event| match &event.change {
            crate::observed_terrain::TerrainChange::Loaded {
                position,
                saved_source: Some((fingerprint, Some(order))),
                ..
            } => Some((*position, (*fingerprint, Arc::clone(order)))),
            _ => None,
        })
        .collect();
    assert_eq!(observed.len(), area.chunks.len());
    for (saved_position, chunk) in &area.chunks {
        let position = ChunkPos {
            x: saved_position.x,
            z: saved_position.z,
        };
        let (fingerprint, order) = observed
            .get(&position)
            .context("saved load event missing")?;
        assert_eq!(*fingerprint, nbt::fingerprint(&chunk.document)?);
        assert_eq!(
            order.as_ref(),
            world.saved_section_order(position).unwrap().as_ref()
        );
    }
    session.end_terrain_observation(&observation)?;
    wait_until(&mut worker, &mut holders, &session, |worker| {
        worker.pending.is_empty()
    })?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert_eq!(worker.completed.len(), 9);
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
    loop {
        match worker.poll_through_structure_starts(&mut task, &mut holders, &session, 64)? {
            GenerationTaskPoll::Waiting { .. } => {
                wait_until(&mut worker, &mut holders, &session, |worker| {
                    worker.pending.is_empty()
                })?;
            }
            GenerationTaskPoll::Yielded => {}
            GenerationTaskPoll::StageBoundary {
                next: GenerationStage::StructureReferences,
            } => break,
            other => anyhow::bail!("unexpected saved structure stage: {other:?}"),
        }
    }
    let mut notifications = 0;
    while let Some(event) = holders.peek_executor_event() {
        let crate::ticking_preparation::TickingExecutorEvent::StructureLoad(id) = event else {
            anyhow::bail!("unexpected saved structure executor event")
        };
        session.dispatch_saved_structure_load(&mut holders, id)?;
        notifications += 1;
    }
    ensure!(
        notifications > 0,
        "no saved structure notification was queued"
    );
    let mut compared = 0;
    for (saved_position, chunk) in &area.chunks {
        let Some(scanned) = scan_saved_starts(&chunk.document, &registry)? else {
            continue;
        };
        if scanned.is_empty() {
            continue;
        }
        let chunk_position = ChunkPos {
            x: saved_position.x,
            z: saved_position.z,
        };
        let loaded = holders
            .preparations_mut()
            .loaded_structures_for_test(session.generation_session_identity(), chunk_position)?
            .context("saved structure notification did not populate the cache")?;
        let actual = loaded
            .iter()
            .map(|(id, refs)| format!("{}:{}={refs}", id.namespace, id.path))
            .collect::<Vec<_>>()
            .join(",");
        let nbt_path = copy.path().join(format!(
            "structure-starts-{}-{}.nbt",
            saved_position.x, saved_position.z
        ));
        std::fs::write(&nbt_path, nbt::write(&chunk.document)?)?;
        let path = nbt_path.to_str().context("test path is not Unicode")?;
        let java = crate::worldgen::postprocessing_java_results(
            "StructureCheckOracle",
            include_str!("../tests/java/StructureCheckOracle.java"),
            &[path],
        );
        assert_eq!(java, [format!("actual|{actual}")]);
        compared += 1;
    }
    ensure!(compared > 0, "fixture has no saved structure starts");
    println!("compared saved structure cache for {compared} chunks");
    loop {
        match worker.poll_through_saved_features(&mut task, &mut holders, &session, 64)? {
            GenerationTaskPoll::Yielded => {}
            GenerationTaskPoll::StageBoundary {
                next: GenerationStage::InitializeLight,
            } => break,
            other => anyhow::bail!("unexpected saved loading result: {other:?}"),
        }
    }
    for saved_position in area.chunks.keys() {
        let position = ChunkPos {
            x: saved_position.x,
            z: saved_position.z,
        };
        for stage in [
            GenerationStage::StructureReferences,
            GenerationStage::Biomes,
            GenerationStage::Terrain,
            GenerationStage::Features,
        ] {
            ensure!(
                holders.generation_stage_succeeded(position, stage),
                "saved loading stage did not complete"
            );
        }
        assert!(!holders.generation_stage_succeeded(position, GenerationStage::InitializeLight));
    }
    assert!(worker.pending.is_empty());
    assert_eq!(holders.peek_executor_event(), None);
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
